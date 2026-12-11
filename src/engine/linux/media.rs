//! Fuente de vídeo en Linux: todavía no se decodifican archivos (fase 0 del
//! port). La fuente existe y su audio entra en el mezclador, pero sin imagen.

use super::audio::AudioInput;
use super::capture::FrameSlot;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Ajustes que cambian sin reiniciar la reproducción.
pub struct VideoControl {
    pub audio: Arc<AudioInput>,
    pub looping: AtomicBool,
}

impl Default for VideoControl {
    fn default() -> Self {
        Self { audio: Arc::new(AudioInput::default()), looping: AtomicBool::new(true) }
    }
}

pub struct VideoPlayer;

impl VideoPlayer {
    pub fn start(path: &str, _slot: Arc<FrameSlot>, _control: Arc<VideoControl>, _active: Arc<AtomicBool>, _fps: u32) -> Self {
        log::info!("Las fuentes de vídeo todavía no se reproducen en Linux: {path}");
        Self
    }
}
