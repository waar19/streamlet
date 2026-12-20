//! DLLs del sistema cargadas al vuelo (`LoadLibrary`): los drivers de vídeo
//! (NVML, NVENC…) son opcionales y la app tiene que abrir sin ellos.

use std::ffi::{CStr, c_void};
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

/// DLL abierta. No se descarga nunca (como en Linux: los drivers dejan hilos vivos).
pub(crate) struct Library(HMODULE);

// SAFETY: un `HMODULE` es un valor opaco que se puede usar desde cualquier hilo;
// `GetProcAddress` es seguro entre hilos.
unsafe impl Send for Library {}
// SAFETY: ver `Send`.
unsafe impl Sync for Library {}

impl Library {
    /// Los controladores opcionales sólo se buscan en el directorio del sistema.
    pub(crate) fn system(name: &str) -> Option<Self> {
        use windows_sys::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: cadena UTF-16 terminada en cero, sin archivo reservado.
        let handle = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        (!handle.is_null()).then_some(Self(handle))
    }

    /// Abre la primera de `names` que exista.
    #[allow(dead_code)]
    pub(crate) fn open(names: &[&str]) -> Option<Self> {
        names.iter().find_map(|name| {
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: nombre en UTF-16 terminado en nulo.
            let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
            (!handle.is_null()).then_some(Self(handle))
        })
    }

    /// Dirección del símbolo `name`, convertida al puntero a función `T`.
    ///
    /// # Safety
    /// `T` tiene que ser un puntero a función `extern "system"`/`"C"` con la
    /// firma exacta que la DLL declara para `name`.
    #[allow(dead_code)]
    pub(crate) unsafe fn get<T: Copy>(&self, name: &CStr) -> Option<T> {
        assert_eq!(size_of::<T>(), size_of::<*mut c_void>(), "un símbolo sólo se convierte a puntero a función");
        // SAFETY: módulo válido (abierto y nunca descargado) y nombre terminado en nulo.
        let symbol = unsafe { GetProcAddress(self.0, name.as_ptr().cast()) }?;
        // SAFETY: el llamante garantiza que `T` es la firma de la función; el
        // tamaño coincide (comprobado arriba).
        Some(unsafe { std::mem::transmute_copy::<_, T>(&symbol) })
    }
}
