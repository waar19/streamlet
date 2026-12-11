//! Quitar el fondo de la cámara en Linux: todavía no hay (pendiente: ONNX
//! Runtime con un modelo de segmentación de personas). La máscara nunca llega,
//! así que la fuente se ve entera.

use super::capture::{FrameSlot, MaskedSlot};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub struct Segmenter {
    pub output: Arc<MaskedSlot>,
    pub fast: bool,
}

impl Segmenter {
    pub fn start(_input: Arc<FrameSlot>, fast: bool, _active: Arc<AtomicBool>) -> Self {
        Self { output: Arc::new(MaskedSlot::default()), fast }
    }
}
