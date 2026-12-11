//! La API de `platform` fuera de macOS (fase 0 del port a Linux).
//!
//! Ofrece lo que la app necesita para compilar y abrir su ventana: información
//! del proceso, pantallas, buffers de imagen en memoria y permisos. Capturar,
//! codificar y componer vídeo todavía no está: cada función lo dice en su
//! documentación y devuelve un valor vacío o un error en lugar de fallar.

pub mod aac;
pub mod audio_capture;
pub mod av;
pub mod camera;
pub mod cg;
pub mod ci;
pub mod cv;
mod dl;
mod gst_util;
pub mod gpu_monitor;
pub mod hw;
pub mod input;
pub mod process;
pub mod screencast;
pub mod video_encode;
