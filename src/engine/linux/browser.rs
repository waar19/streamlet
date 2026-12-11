//! Fuente de navegador en Linux: todavía no hay (pendiente: WebKitGTK o CEF).

use super::capture::FrameSlot;
use crate::config::BrowserSource;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub struct BrowserCapture;

impl BrowserCapture {
    pub fn start(_source: &BrowserSource, _slot: Arc<FrameSlot>, _active: Arc<AtomicBool>) -> Self {
        log::info!("Las fuentes de navegador todavía no están disponibles en Linux");
        Self
    }
}
