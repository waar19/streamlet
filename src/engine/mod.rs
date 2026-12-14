pub mod app_audio;
pub mod audio;
#[cfg_attr(not(target_os = "macos"), path = "linux/browser.rs")]
pub mod browser;
pub mod capture;
pub mod clip;
#[cfg_attr(not(target_os = "macos"), path = "linux/compositor.rs")]
pub mod compositor;
pub mod core;
#[cfg_attr(not(target_os = "macos"), path = "linux/devices.rs")]
pub mod devices;
pub mod enhanced;
pub mod flv;
pub mod gpu;
#[cfg_attr(not(target_os = "macos"), path = "linux/media.rs")]
pub mod media;
pub mod output;
pub mod recorder;
pub mod rtmp;
#[cfg_attr(not(target_os = "macos"), path = "linux/segment.rs")]
pub mod segment;
pub mod sys;
#[cfg_attr(not(target_os = "macos"), path = "linux/video_encoder.rs")]
pub mod video_encoder;
pub mod voice;

pub use self::core::{ClipState, DestStats, Engine, FrameHealth, Stats, link::LinkEstimate};
pub use self::output::DestState;

use self::audio::AudioInput;
use self::capture::{CaptureKey, FrameSlot};
use crate::config::VideoSettings;
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub(super) fn frame_timings_enabled() -> bool {
    std::env::var_os("MIDULIVE_FRAME_TIMINGS").is_some_and(|v| v == "1")
}

/// Arranca la captura de vídeo para `key`. La sesión se detiene al soltar el valor devuelto.
/// `control` sólo se usa con vídeos: su audio y si se repite. `consuming` indica
/// si alguien usa los frames (las páginas web no se capturan si no); `shown`,
/// si además la escena las muestra (las pantallas en espera van a 1 fps).
pub fn start_capture(
    key: &CaptureKey,
    slot: Arc<FrameSlot>,
    video: &VideoSettings,
    control: Option<Arc<media::VideoControl>>,
    consuming: &Arc<AtomicBool>,
    shown: &Arc<AtomicBool>,
) -> Arc<dyn Any + Send + Sync> {
    use devices::{AvCapture, ScreenCapture, ScreenTarget};
    match key {
        CaptureKey::Display { display, cursor } => {
            let target = ScreenTarget::Display { display: display.clone(), cursor: *cursor };
            Arc::new(ScreenCapture::start(target, Some(slot), None, video, Some(shown.clone())))
        }
        CaptureKey::Window(id) => {
            let target = ScreenTarget::Window(*id);
            Arc::new(ScreenCapture::start(target, Some(slot), None, video, Some(shown.clone())))
        }
        CaptureKey::Camera(device) => {
            Arc::new(AvCapture::camera(device, slot, (video.camera_height(), video.fps), consuming.clone()))
        }
        CaptureKey::Video(path) => {
            Arc::new(media::VideoPlayer::start(path, slot, control.unwrap_or_default(), consuming.clone(), video.fps))
        }
        CaptureKey::Browser(source) => Arc::new(browser::BrowserCapture::start(source, slot, consuming.clone())),
    }
}

pub fn start_mic(device: Option<&str>, input: Arc<AudioInput>) -> Option<Arc<dyn Any + Send + Sync>> {
    Some(Arc::new(devices::AvCapture::microphone(device, input)))
}

/// ¿Se puede usar Enhanced Broadcasting? Pide varias calidades a la vez: sin
/// codificador por hardware serían varios x264 y el directo se cortaría, así
/// que Twitch recibe entonces la emisión normal.
#[cfg(target_os = "macos")]
pub fn enhanced_supported() -> bool {
    true
}

#[cfg(not(target_os = "macos"))]
pub fn enhanced_supported() -> bool {
    use platform::video_encode::{self as ve, Codec};
    ve::candidates(Codec::H264, true).into_iter().filter(|b| b.is_hardware()).any(|b| ve::works(b, Codec::H264))
}

pub fn start_system_audio(input: Arc<AudioInput>) -> Option<Arc<dyn Any + Send + Sync>> {
    let video = VideoSettings::default();
    Some(Arc::new(devices::ScreenCapture::start(devices::ScreenTarget::SystemAudio, None, Some(input), &video, None)))
}
