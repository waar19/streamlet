//! Bibliotecas del sistema cargadas al vuelo (`dlopen`): los drivers de vídeo
//! (VA-API, CUDA, NVENC) son opcionales y la app tiene que abrir sin ellos.

use std::ffi::{CStr, CString, c_void};

/// Biblioteca abierta. No se cierra nunca: los drivers de NVIDIA dejan hilos y
/// manejadores vivos que fallan si la biblioteca desaparece, y cada una se abre
/// una sola vez por proceso.
pub(crate) struct Library(*mut c_void);

// SAFETY: un manejador de `dlopen` es un valor opaco que se puede usar desde
// cualquier hilo; `dlsym` es seguro entre hilos.
unsafe impl Send for Library {}
// SAFETY: ver `Send`.
unsafe impl Sync for Library {}

impl Library {
    /// Abre la primera de `names` que exista.
    pub(crate) fn open(names: &[&str]) -> Option<Self> {
        names.iter().find_map(|name| {
            let name = CString::new(*name).ok()?;
            // SAFETY: nombre terminado en nulo; RTLD_LOCAL no exporta sus
            // símbolos al resto del proceso.
            let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            (!handle.is_null()).then_some(Self(handle))
        })
    }

    /// Dirección del símbolo `name`, convertida al puntero a función `T`.
    ///
    /// # Safety
    /// `T` tiene que ser un puntero a función `extern "C"` con la firma exacta
    /// que la biblioteca declara para `name`.
    pub(crate) unsafe fn get<T: Copy>(&self, name: &CStr) -> Option<T> {
        assert_eq!(size_of::<T>(), size_of::<*mut c_void>(), "un símbolo sólo se convierte a puntero a función");
        // SAFETY: manejador válido (se abrió con dlopen y nunca se cierra) y nombre terminado en nulo.
        let symbol = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        // SAFETY: el llamante garantiza que `T` es la firma de la función; el
        // tamaño coincide (comprobado arriba).
        (!symbol.is_null()).then(|| unsafe { std::mem::transmute_copy::<*mut c_void, T>(&symbol) })
    }
}
