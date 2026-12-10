use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Sample, SampleFormat, StreamConfig};
use evdev::uinput::{VirtualDevice, VirtualDeviceBuilder};
use evdev::{AttributeSet, Device, EventType, InputEvent, Key};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const DEFAULT_SERVER_URL: &str = "https://mackbook-pro-m1.tail31d879.ts.net:8466";
const VIRTUAL_KBD_NAME: &str = "FreeFlow Virtual Keyboard";
const TARGET_SAMPLE_RATE: u32 = 16_000;

fn start_pill_overlay() {
    let pill_bin = env::var("FREEFLOW_PILL_BIN")
        .unwrap_or_else(|_| "/home/mackenzie/.local/bin/freeflow-pill.py".to_string());
    if !std::path::Path::new(&pill_bin).exists() {
        return;
    }
    let display = env::var("DISPLAY").unwrap_or_else(|_| ":0".to_string());
    match Command::new("python3")
        .arg(&pill_bin)
        .env("DISPLAY", display)
        .env("GDK_BACKEND", "x11")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(_) => eprintln!("[pill] started {pill_bin}"),
        Err(e) => eprintln!("[pill] failed to start {pill_bin}: {e}"),
    }
}

fn set_pill_state(state: &str, detail: &str) {
    let runtime_dir = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    let sock_path = format!("{runtime_dir}/freeflow-pill-ui.sock");
    let ok = UnixStream::connect(&sock_path)
        .and_then(|mut s| s.write_all(format!("{state}\n").as_bytes()))
        .is_ok();
    if !ok && !detail.is_empty() && state == "error" {
        let _ = Command::new("notify-send")
            .args([
                "-a",
                "FreeFlow",
                "-t",
                "1500",
                "-h",
                "string:x-canonical-private-synchronous:freeflow",
                "FreeFlow",
                detail,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

fn build_virtual_keyboard() -> Result<VirtualDevice, String> {
    let mut keys = AttributeSet::<Key>::new();
    keys.insert(Key::KEY_LEFTCTRL);
    keys.insert(Key::KEY_LEFTSHIFT);
    keys.insert(Key::KEY_V);
    VirtualDeviceBuilder::new()
        .map_err(|e| format!("uinput open failed: {e}"))?
        .name(VIRTUAL_KBD_NAME)
        .with_keys(&keys)
        .map_err(|e| format!("uinput with_keys failed: {e}"))?
        .build()
        .map_err(|e| format!("uinput build failed: {e}"))
}

fn paste_text(vkbd: &mut VirtualDevice, text: &str) -> Result<(), String> {
    let mut child = Command::new("wl-copy")
        .args(["--type", "text/plain;charset=utf-8"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("wl-copy spawn failed: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| format!("wl-copy stdin write failed: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("wl-copy wait failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "wl-copy exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    thread::sleep(Duration::from_millis(100));
    let steps = [
        InputEvent::new(EventType::KEY, Key::KEY_LEFTCTRL.code(), 1),
        InputEvent::new(EventType::KEY, Key::KEY_V.code(), 1),
        InputEvent::new(EventType::KEY, Key::KEY_V.code(), 0),
        InputEvent::new(EventType::KEY, Key::KEY_LEFTCTRL.code(), 0),
    ];
    for ev in steps {
        vkbd.emit(&[ev])
            .map_err(|e| format!("uinput emit Ctrl+V failed: {e}"))?;
        thread::sleep(Duration::from_millis(18));
    }
    Ok(())
}

fn resample_mono_to_16k(samples: &[f32], src_rate: u32, channels: usize) -> Vec<i16> {
    if samples.is_empty() || channels == 0 || src_rate == 0 {
        return Vec::new();
    }
    let frames = samples.len() / channels;
    if frames == 0 {
        return Vec::new();
    }
    let mut mono = Vec::with_capacity(frames);
    for f in 0..frames {
        let mut sum = 0.0f32;
        for ch in 0..channels {
            sum += samples[f * channels + ch];
        }
        mono.push(sum / (channels as f32));
    }
    let out_len = ((frames as f64) * (TARGET_SAMPLE_RATE as f64) / (src_rate as f64)).round() as usize;
    if out_len == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src_pos = (i as f64) * (src_rate as f64) / (TARGET_SAMPLE_RATE as f64);
        let idx = src_pos.floor() as usize;
        let frac = (src_pos - idx as f64) as f32;
        let s0 = mono[idx.min(frames - 1)];
        let s1 = mono[(idx + 1).min(frames - 1)];
        let val = (s0 + (s1 - s0) * frac).clamp(-1.0, 1.0);
        out.push((val * i16::MAX as f32) as i16);
    }
    out
}

fn encode_wav_16k_mono(pcm: &[i16]) -> Vec<u8> {
    let data_len = (pcm.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&TARGET_SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&(TARGET_SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for s in pcm {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav
}

struct AudioCapture {
    stop_flag: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<Vec<u8>>>,
}

impl AudioCapture {
    fn start() -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| "No default audio input device found".to_string())?;
        let supported = device
            .default_input_config()
            .map_err(|e| format!("default_input_config failed: {e}"))?;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let src_rate = config.sample_rate.0;
        let channels = config.channels as usize;

        let buf = Arc::new(Mutex::new(Vec::<f32>::new()));
        let buf_cb = Arc::clone(&buf);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop_flag);

        let handle = thread::spawn(move || {
            let err_fn = |err| eprintln!("[audio] stream error: {err}");
            let stream = match sample_format {
                SampleFormat::F32 => device.build_input_stream(
                    &config,
                    move |data: &[f32], _| {
                        if let Ok(mut b) = buf_cb.lock() {
                            b.extend_from_slice(data);
                        }
                    },
                    err_fn,
                    None,
                ),
                SampleFormat::I16 => device.build_input_stream(
                    &config,
                    move |data: &[i16], _| {
                        if let Ok(mut b) = buf_cb.lock() {
                            b.extend(data.iter().map(|s| s.to_sample::<f32>()));
                        }
                    },
                    err_fn,
                    None,
                ),
                SampleFormat::U16 => device.build_input_stream(
                    &config,
                    move |data: &[u16], _| {
                        if let Ok(mut b) = buf_cb.lock() {
                            b.extend(data.iter().map(|s| s.to_sample::<f32>()));
                        }
                    },
                    err_fn,
                    None,
                ),
                other => {
                    eprintln!("[audio] unsupported sample format: {other:?}");
                    return Vec::new();
                }
            };

            let stream = match stream {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("[audio] build_input_stream failed: {e}");
                    return Vec::new();
                }
            };
            if let Err(e) = stream.play() {
                eprintln!("[audio] stream.play failed: {e}");
                return Vec::new();
            }
            while !stop_thread.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(20));
            }
            drop(stream);

            let raw = buf.lock().map(|b| b.clone()).unwrap_or_default();
            let pcm = resample_mono_to_16k(&raw, src_rate, channels);
            encode_wav_16k_mono(&pcm)
        });

        Ok(Self {
            stop_flag,
            handle: Some(handle),
        })
    }

    fn stop_and_take_wav(mut self) -> Vec<u8> {
        self.stop_flag.store(true, Ordering::Relaxed);
        self.handle
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default()
    }
}

fn transcribe_wav(server_url: &str, wav: &[u8]) -> Result<String, String> {
    let boundary = "----FreeFlowLinuxBoundary7MA4YWxkTrZu0gW";
    let mut body = Vec::with_capacity(wav.len() + 512);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-large-v3-turbo\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let url = format!("{}/v1/audio/transcriptions", server_url.trim_end_matches('/'));
    let resp = ureq::post(&url)
        .timeout(Duration::from_secs(120))
        .set("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
        .set("X-FreeFlow-Log-History", "1")
        .set("X-FreeFlow-Device", "macksurface-linux")
        .send_bytes(&body)
        .map_err(|e| format!("HTTP POST failed: {e}"))?;

    let mut text_resp = String::new();
    resp.into_reader()
        .read_to_string(&mut text_resp)
        .map_err(|e| format!("read response failed: {e}"))?;
    let parsed: serde_json::Value =
        serde_json::from_str(&text_resp).map_err(|e| format!("JSON parse failed: {e}"))?;
    Ok(parsed
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string())
}

#[derive(Default)]
struct ComboState {
    lctrl: bool,
    rctrl: bool,
    lalt: bool,
    ralt: bool,
    lmeta: bool,
    rmeta: bool,
    armed: bool,
    last_trigger: Option<Instant>,
}

impl ComboState {
    fn new() -> Self {
        Self {
            armed: true,
            ..Default::default()
        }
    }

    fn update(&mut self, key: Key, pressed: bool) -> bool {
        match key {
            Key::KEY_LEFTCTRL => self.lctrl = pressed,
            Key::KEY_RIGHTCTRL => self.rctrl = pressed,
            Key::KEY_LEFTALT => self.lalt = pressed,
            Key::KEY_RIGHTALT => self.ralt = pressed,
            Key::KEY_LEFTMETA => self.lmeta = pressed,
            Key::KEY_RIGHTMETA => self.rmeta = pressed,
            _ => return false,
        }
        let all_down =
            (self.lctrl || self.rctrl) && (self.lalt || self.ralt) && (self.lmeta || self.rmeta);
        if all_down {
            if self.armed {
                let debounced = self
                    .last_trigger
                    .map(|t| t.elapsed() >= Duration::from_millis(250))
                    .unwrap_or(true);
                if debounced {
                    self.armed = false;
                    self.last_trigger = Some(Instant::now());
                    return true;
                }
            }
        } else {
            self.armed = true;
        }
        false
    }
}

enum Action {
    Toggle,
    Finish,
    Cancel,
}

fn spawn_combo_listeners(tx: mpsc::Sender<Action>) -> usize {
    let mut count = 0usize;
    let Ok(entries) = fs::read_dir("/dev/input") else {
        return 0;
    };
    let state = Arc::new(Mutex::new(ComboState::new()));
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !fname.starts_with("event") {
            continue;
        }
        let Ok(mut dev) = Device::open(&path) else {
            continue;
        };
        let name = dev.name().unwrap_or("").to_string();
        if name == VIRTUAL_KBD_NAME {
            continue;
        }
        let Some(keys) = dev.supported_keys() else {
            continue;
        };
        if !(keys.contains(Key::KEY_SPACE)
            && (keys.contains(Key::KEY_LEFTCTRL) || keys.contains(Key::KEY_RIGHTCTRL))
            && (keys.contains(Key::KEY_LEFTALT) || keys.contains(Key::KEY_RIGHTALT))
            && (keys.contains(Key::KEY_LEFTMETA) || keys.contains(Key::KEY_RIGHTMETA)))
        {
            continue;
        }

        eprintln!("[hotkey] listening on {} ({})", path.display(), name);
        let tx_dev = tx.clone();
        let state_dev = Arc::clone(&state);
        count += 1;
        thread::spawn(move || loop {
            match dev.fetch_events() {
                Ok(events) => {
                    for ev in events {
                        if ev.event_type() == EventType::KEY && (ev.value() == 0 || ev.value() == 1)
                        {
                            let key = Key::new(ev.code());
                            let pressed = ev.value() == 1;
                            if let Ok(mut st) = state_dev.lock() {
                                if st.update(key, pressed) {
                                    let _ = tx_dev.send(Action::Toggle);
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    eprintln!("[hotkey] device {} disconnected: {e}", path.display());
                    break;
                }
            }
        });
    }
    count
}

fn spawn_ipc_listener(tx: mpsc::Sender<Action>) {
    let runtime_dir = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    let sock_path = format!("{runtime_dir}/freeflow-linux.sock");
    let _ = fs::remove_file(&sock_path);
    let Ok(listener) = UnixListener::bind(&sock_path) else {
        eprintln!("[ipc] failed to bind {sock_path}");
        return;
    };
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok() {
                match line.trim() {
                    "finish" => {
                        let _ = tx.send(Action::Finish);
                    }
                    "cancel" => {
                        let _ = tx.send(Action::Cancel);
                    }
                    _ => {}
                }
            }
        }
    });
}

fn main() {
    let server_url = env::var("FREEFLOW_SERVER_URL").unwrap_or_else(|_| DEFAULT_SERVER_URL.to_string());

    let args: Vec<String> = env::args().collect();
    if args.iter().any(|a| a == "--health") {
        let url = format!("{}/health", server_url.trim_end_matches('/'));
        match ureq::get(&url).timeout(Duration::from_secs(10)).call() {
            Ok(r) => {
                let s = r.into_string().unwrap_or_default();
                println!("OK: {s}");
                return;
            }
            Err(e) => {
                eprintln!("FAIL: {e}");
                std::process::exit(1);
            }
        }
    }

    let mut vkbd = match build_virtual_keyboard() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[fatal] {e}");
            std::process::exit(1);
        }
    };

    let (tx, rx) = mpsc::channel::<Action>();
    start_pill_overlay();
    spawn_ipc_listener(tx.clone());
    let n_kbd = spawn_combo_listeners(tx);
    if n_kbd == 0 {
        eprintln!("[fatal] No accessible keyboard devices found in /dev/input/event*");
        std::process::exit(1);
    }

    eprintln!(
        "[freeflow-linux] ready: server={server_url} hotkey=Ctrl+Alt+Super (toggle) keyboards={n_kbd}"
    );
    set_pill_state("idle", "");

    let mut active_capture: Option<(AudioCapture, Instant)> = None;
    for action in rx {
        match action {
            Action::Cancel => {
                if let Some((cap, _)) = active_capture.take() {
                    let _ = cap.stop_and_take_wav();
                    eprintln!("[state] recording cancelled");
                }
                set_pill_state("idle", "");
            }
            Action::Toggle | Action::Finish => {
                if let Some((cap, started_at)) = active_capture.take() {
                    let elapsed = started_at.elapsed();
                    let wav = cap.stop_and_take_wav();
                    if elapsed < Duration::from_millis(250) || wav.len() <= 44 {
                        eprintln!("[state] ignored short recording ({elapsed:?})");
                        set_pill_state("idle", "");
                        continue;
                    }
                    eprintln!(
                        "[state] transcribing {:.1} KB WAV ({elapsed:?})...",
                        wav.len() as f64 / 1024.0
                    );
                    set_pill_state("transcribing", "");
                    match transcribe_wav(&server_url, &wav) {
                        Ok(text) if !text.is_empty() => {
                            eprintln!("[stt] -> {text:?}");
                            if let Err(e) = paste_text(&mut vkbd, &text) {
                                eprintln!("[error] paste failed: {e}");
                                set_pill_state("error", &e);
                            } else {
                                set_pill_state("idle", "");
                            }
                        }
                        Ok(_) => {
                            eprintln!("[stt] empty transcript");
                            set_pill_state("idle", "");
                        }
                        Err(e) => {
                            eprintln!("[error] transcribe failed: {e}");
                            set_pill_state("error", &e);
                        }
                    }
                } else if matches!(action, Action::Toggle) {
                    match AudioCapture::start() {
                        Ok(cap) => {
                            active_capture = Some((cap, Instant::now()));
                            set_pill_state("recording", "");
                            eprintln!("[state] recording started");
                        }
                        Err(e) => {
                            eprintln!("[error] failed to start audio capture: {e}");
                            set_pill_state("error", &e);
                        }
                    }
                }
            }
        }
    }
}
