//! The default output device's volume and mute, through Core Audio, for the
//! bar's volume segment. Every call must come from a thread that has called
//! [`init_thread`].

use std::cell::RefCell;
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Volume {
    /// 0..=100.
    pub percent: u8,
    pub muted: bool,
}

/// How long the default device's volume control is reused before asking
/// again, so a change of output device (headphones plugged in) is picked
/// up.
const ENDPOINT_TTL: Duration = Duration::from_secs(5);

thread_local! {
    static ENDPOINT: RefCell<Option<(Instant, IAudioEndpointVolume)>> = const { RefCell::new(None) };
}

/// Initialise COM on the calling thread, as the other calls need.
pub fn init_thread() {
    // SAFETY: called once per thread before any COM use on it; a repeat
    // call just returns S_FALSE.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
}

fn with_endpoint<T>(
    f: impl FnOnce(&IAudioEndpointVolume) -> windows::core::Result<T>,
) -> Option<T> {
    ENDPOINT.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed() >= ENDPOINT_TTL)
        {
            *slot = default_endpoint().map(|e| (Instant::now(), e));
        }
        let (_, endpoint) = slot.as_ref()?;
        match f(endpoint) {
            Ok(v) => Some(v),
            Err(_) => {
                // The device may have gone; ask again next time.
                *slot = None;
                None
            }
        }
    })
}

fn default_endpoint() -> Option<IAudioEndpointVolume> {
    // SAFETY: COM is initialised on this thread (`init_thread`).
    unsafe {
        let devices: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        device
            .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
            .ok()
    }
}

fn read(endpoint: &IAudioEndpointVolume) -> windows::core::Result<Volume> {
    // SAFETY: endpoint is a live COM object on this thread.
    unsafe {
        let level = endpoint.GetMasterVolumeLevelScalar()?;
        let muted = endpoint.GetMute()?.as_bool();
        Ok(Volume {
            percent: (level.clamp(0.0, 1.0) * 100.0).round() as u8,
            muted,
        })
    }
}

/// The default output device's volume, or `None` if there's no output
/// device.
pub fn get() -> Option<Volume> {
    with_endpoint(read)
}

/// Raise or lower the volume by `points` percentage points, unmuting.
pub fn change(points: i32) -> Option<Volume> {
    with_endpoint(|endpoint| {
        let now = read(endpoint)?;
        let target = (i32::from(now.percent) + points).clamp(0, 100) as f32 / 100.0;
        // SAFETY: endpoint is live; a null event context is allowed.
        unsafe {
            endpoint.SetMasterVolumeLevelScalar(target, std::ptr::null())?;
            if now.muted && points > 0 {
                endpoint.SetMute(false, std::ptr::null())?;
            }
        }
        read(endpoint)
    })
}

/// Mute or unmute.
pub fn toggle_mute() -> Option<Volume> {
    with_endpoint(|endpoint| {
        let now = read(endpoint)?;
        // SAFETY: endpoint is live; a null event context is allowed.
        unsafe { endpoint.SetMute(!now.muted, std::ptr::null())? };
        read(endpoint)
    })
}
