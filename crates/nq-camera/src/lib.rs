//! Live webcam preview ("mirror") through Media Foundation. Frames are only handed to the
//! callback: never saved or sent anywhere. Nothing (thread, COM, MF) exists until `start()`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use windows::core::{Result, HRESULT};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED};

pub enum Event {
    Frame { width: u32, height: u32, rgba: Vec<u8> },
    Error(String),
}

pub struct Camera {
    stop: Arc<AtomicBool>,
    _thread: JoinHandle<()>, // detached on drop: the thread finishes the teardown by itself
}

impl Camera {
    /// Starts capture on a background thread; `on_event` runs on that thread.
    pub fn start(on_event: impl Fn(Event) + Send + 'static) -> Camera {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let _thread = std::thread::spawn(move || {
            if let Err(e) = run(&flag, &on_event) {
                if !flag.load(Ordering::Relaxed) {
                    on_event(Event::Error(message(e.code())));
                }
            }
        });
        Camera { stop, _thread }
    }

    /// Idempotent; also called by Drop. Returns at once (teardown takes ~0.4 s, too long for a
    /// UI thread); the capture thread then releases the camera and exits. A frame already being
    /// converted may still be delivered right after this call.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Cheap enumeration only (no streaming, light stays off).
pub fn has_camera() -> bool {
    Mf::start().and_then(|_mf| unsafe { devices().map(|d| !d.is_empty()) }).unwrap_or(false)
}

fn message(code: HRESULT) -> String {
    match code {
        MF_E_HW_MFT_FAILED_START_STREAMING | MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED | MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED => {
            "The camera is in use by another app.".into()
        }
        _ => "No camera found, or Windows blocks access (Settings → Privacy → Camera).".into(),
    }
}

/// COM + MF for the current thread; declare it before any MF object so it drops last.
struct Mf {
    com: bool,
}

impl Mf {
    fn start() -> Result<Mf> {
        unsafe {
            // RPC_E_CHANGED_MODE (caller is STA) is fine for MF; only undo what we did.
            let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                if com {
                    CoUninitialize();
                }
                return Err(e);
            }
            Ok(Mf { com })
        }
    }
}

impl Drop for Mf {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            if self.com {
                CoUninitialize();
            }
        }
    }
}

unsafe fn attributes() -> Result<IMFAttributes> {
    let mut a = None;
    MFCreateAttributes(&mut a, 1)?;
    a.ok_or_else(|| E_FAIL.into())
}

unsafe fn devices() -> Result<Vec<IMFActivate>> {
    let attrs = attributes()?;
    attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
    let (mut list, mut n) = (std::ptr::null_mut(), 0);
    MFEnumDeviceSources(&attrs, &mut list, &mut n)?;
    let out = (0..n as usize).filter_map(|i| list.add(i).read()).collect();
    CoTaskMemFree(Some(list as _));
    Ok(out)
}

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const FRAME_GAP: i64 = 600_000; // 60 ms in 100 ns units: caps a 30/60 fps camera at 15 fps

fn run(stop: &AtomicBool, on_event: &dyn Fn(Event)) -> Result<()> {
    let _mf = Mf::start()?;
    unsafe {
        let first = devices()?.into_iter().next();
        let source: IMFMediaSource = first.ok_or(windows::core::Error::from(MF_E_NO_CAPTURE_DEVICES_AVAILABLE))?.ActivateObject()?;
        let r = stream(&source, stop, on_event);
        let _ = source.Shutdown(); // releases the device: the camera light turns off
        r
    }
}

unsafe fn stream(source: &IMFMediaSource, stop: &AtomicBool, on_event: &dyn Fn(Event)) -> Result<()> {
    let attrs = attributes()?;
    attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?; // YUV/MJPG -> RGB32, no scaling
    let reader = MFCreateSourceReaderFromMediaSource(source, &attrs)?;

    // The native type nearest 640x360 keeps decoding cheap; the reader only converts colour.
    let mut best: Option<(u32, IMFMediaType)> = None;
    for i in 0.. {
        let Ok(t) = reader.GetNativeMediaType(STREAM, i) else { break };
        let (w, h) = size(&t);
        let d = w.abs_diff(640) + h.abs_diff(360);
        if best.as_ref().is_none_or(|(bd, _)| d < *bd) {
            best = Some((d, t));
        }
    }
    if let Some((_, t)) = best {
        reader.SetCurrentMediaType(STREAM, None, &t)?;
    }
    let out = MFCreateMediaType()?;
    out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
    reader.SetCurrentMediaType(STREAM, None, &out)?;

    let mut fmt = format(&reader)?;
    let mut last: Option<i64> = None;
    while !stop.load(Ordering::Relaxed) {
        let (mut flags, mut ts, mut sample) = (0u32, 0i64, None);
        reader.ReadSample(STREAM, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))?;
        let flags = MF_SOURCE_READER_FLAG(flags as i32);
        if flags.0 & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) != 0 {
            return Err(MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED.into());
        }
        if flags.0 & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 != 0 {
            fmt = format(&reader)?;
        }
        let Some(sample) = sample else { continue };
        if last.is_some_and(|l| ts - l < FRAME_GAP) {
            continue; // dropped before any conversion
        }
        last = Some(ts);
        let (w, h, stride) = fmt;
        let rgba = pixels(&sample, w, h, stride)?;
        if !stop.load(Ordering::Relaxed) {
            on_event(Event::Frame { width: w, height: h, rgba });
        }
    }
    Ok(())
}

unsafe fn size(t: &IMFMediaType) -> (u32, u32) {
    let v = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
    ((v >> 32) as u32, v as u32)
}

/// (width, height, default stride); a negative stride means bottom-up rows.
unsafe fn format(reader: &IMFSourceReader) -> Result<(u32, u32, i32)> {
    let t = reader.GetCurrentMediaType(STREAM)?;
    let (w, h) = size(&t);
    if w == 0 || h == 0 {
        return Err(MF_E_INVALIDMEDIATYPE.into());
    }
    let stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(w as i32 * 4, |s| s as i32);
    Ok((w, h, stride))
}

unsafe fn pixels(sample: &IMFSample, w: u32, h: u32, stride: i32) -> Result<Vec<u8>> {
    let (w, h) = (w as usize, h as usize);
    let buf = sample.ConvertToContiguousBuffer()?;
    // Lock() lays rows out by the default stride (2D buffers included), so its sign tells bottom-up.
    let (mut p, mut len) = (std::ptr::null_mut(), 0);
    buf.Lock(&mut p, None, Some(&mut len))?;
    let span = (h - 1) * stride.unsigned_abs() as usize + w * 4;
    let out = (len as usize >= span).then(|| bgrx_to_rgba_mirrored(std::slice::from_raw_parts(p, span), w, h, stride as isize));
    buf.Unlock()?;
    out.ok_or_else(|| MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED.into())
}

/// BGRX rows (stride < 0 = bottom-up) to tightly packed, top-down, horizontally mirrored RGBA.
fn bgrx_to_rgba_mirrored(src: &[u8], w: usize, h: usize, stride: isize) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let row = if stride < 0 { (h - 1 - y) * stride.unsigned_abs() } else { y * stride as usize };
        for px in src[row..row + w * 4].chunks_exact(4).rev() {
            out.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2x2 image with 1 byte of row padding (stride 9). Pixel value n = (B, G, R) = (n, n+10, n+20).
    // Top row: n=1, n=2; bottom row: n=3, n=4.
    fn px(n: u8) -> [u8; 4] {
        [n, n + 10, n + 20, 0]
    }
    fn rgba(n: u8) -> [u8; 4] {
        [n + 20, n + 10, n, 255]
    }
    fn expected() -> Vec<u8> {
        [rgba(2), rgba(1), rgba(4), rgba(3)].concat() // mirrored, top-down
    }

    #[test]
    fn top_down() {
        let src = [&px(1)[..], &px(2), &[9], &px(3), &px(4), &[9]].concat();
        assert_eq!(bgrx_to_rgba_mirrored(&src, 2, 2, 9), expected());
    }

    #[test]
    fn bottom_up() {
        let src = [&px(3)[..], &px(4), &[9], &px(1), &px(2), &[9]].concat();
        assert_eq!(bgrx_to_rgba_mirrored(&src, 2, 2, -9), expected());
    }

    #[test]
    fn messages() {
        assert_eq!(message(MF_E_HW_MFT_FAILED_START_STREAMING), "The camera is in use by another app.");
        assert!(message(windows::Win32::Foundation::E_ACCESSDENIED).starts_with("No camera found"));
    }

    /// Manual: `cargo test -p nq-camera -- --ignored --nocapture`. The camera light turns on briefly.
    #[test]
    #[ignore]
    fn live_camera() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let present = has_camera();
        println!("has_camera() = {present} in {:?}", t0.elapsed());

        let (tx, rx) = mpsc::channel();
        let t0 = Instant::now();
        let mut cam = Camera::start(move |e| {
            let _ = tx.send(e);
        });
        let (mut frames, mut first) = (Vec::new(), None);
        while frames.len() < 5 && t0.elapsed() < Duration::from_secs(6) {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(Event::Frame { width, height, rgba }) => {
                    assert_eq!(rgba.len(), width as usize * height as usize * 4);
                    assert!(width > 0 && height > 0);
                    first.get_or_insert(t0.elapsed());
                    frames.push((t0.elapsed(), width, height));
                }
                Ok(Event::Error(m)) => {
                    println!("error: {m}");
                    break;
                }
                Err(_) => {}
            }
        }
        let t1 = Instant::now();
        cam.stop();
        println!("stop() returned in {:?}", t1.elapsed());
        while !cam._thread.is_finished() && t1.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("capture thread exited (camera released): {} after {:?}", cam._thread.is_finished(), t1.elapsed());
        println!("first frame after {first:?}; frames: {frames:?}");
        if let [(a, ..), .., (b, ..)] = frames[..] {
            println!("~{:.1} fps", (frames.len() - 1) as f64 / (b - a).as_secs_f64());
        }
        assert!(!present || !frames.is_empty(), "camera present but no frames");
        assert!(cam._thread.is_finished(), "capture thread did not exit after stop()");
    }
}
