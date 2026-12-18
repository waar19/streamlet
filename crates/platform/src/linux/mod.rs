//! La API de `platform` fuera de macOS: Linux y Windows, sobre GStreamer.
//!
//! Captura, audio y codificación se comparten entre los dos sistemas, con lo
//! poco que cambia (el elemento de GStreamer de la cámara, del micrófono…) en
//! bloques `cfg`. Lo que es del todo distinto (pantallas, datos del proceso,
//! carga de bibliotecas, lecturas de la GPU) tiene su versión de Windows en
//! `../windows/`, con la misma API, y se elige con `#[path]`.

pub mod aac;
pub mod audio_capture;
pub mod av;
pub mod camera;
pub mod cg;
pub mod ci;
pub mod cv;
#[cfg_attr(windows, path = "../windows/dl.rs")]
mod dl;
pub mod global_shortcuts;
mod gst_util;
#[cfg_attr(windows, path = "../windows/gpu_monitor.rs")]
pub mod gpu_monitor;
pub mod hw;
pub mod input;
pub mod net;
#[cfg_attr(windows, path = "../windows/process.rs")]
pub mod process;
#[cfg_attr(windows, path = "../windows/screencast.rs")]
pub mod screencast;
pub mod video_encode;
