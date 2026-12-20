//! Windows Graphics Capture por eventos. El hilo propietario inicializa WinRT
//! y mantiene vivo el pool hasta que el pipeline libera las texturas.
use gst::{glib::translate::from_glib_full, prelude::*};
use gstreamer as gst;
use gstreamer_app as gst_app;
use libloading::os::windows::Library;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::{cell::Cell, ffi::c_void, ptr, time::Instant};
use std::{sync::mpsc, time::Duration};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureSession};
use windows::{
    Win32::{
        Graphics::{
            Direct3D10::ID3D10Multithread,
            Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11Texture2D},
        },
        System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess,
    },
    core::Interface,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type WrapDevice = unsafe extern "C" fn(*mut c_void) -> *mut gst::ffi::GstObject;
type WrapTexture = unsafe extern "C" fn(
    *mut c_void,
    *mut gst::ffi::GstObject,
    *mut c_void,
    usize,
    *mut c_void,
    unsafe extern "C" fn(*mut c_void),
) -> *mut gst::ffi::GstMemory;

unsafe extern "C" fn release_frame(data: *mut c_void) {
    // SAFETY: se transfiere una única Box al GstMemory en push.
    drop(unsafe { Box::from_raw(data.cast::<Frame>()) });
}

pub(super) struct Frame(windows::Graphics::Capture::Direct3D11CaptureFrame);

impl Drop for Frame {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

struct Apartment(std::marker::PhantomData<*mut ()>);
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: la instancia se crea sólo tras inicializar este hilo.
        unsafe { windows::Win32::System::WinRT::RoUninitialize() };
    }
}

const RESIZE_SETTLE: Duration = Duration::from_millis(300);
type CaptureSizeChange = Option<((i32, i32), Instant)>;

#[derive(Debug, PartialEq, Eq)]
enum CaptureSize {
    Original,
    Settling,
    Changed,
}

fn capture_size_decision(
    change: &mut CaptureSizeChange,
    original: (i32, i32),
    received: (i32, i32),
    now: Instant,
) -> CaptureSize {
    if received == original {
        *change = None;
        return CaptureSize::Original;
    }
    if received.0 <= 0 || received.1 <= 0 {
        *change = None;
        return CaptureSize::Settling;
    }
    if let Some((size, since)) = *change && size == received {
        return if now.duration_since(since) >= RESIZE_SETTLE {
            CaptureSize::Changed
        } else {
            CaptureSize::Settling
        };
    }
    *change = Some((received, now));
    CaptureSize::Settling
}

#[derive(Debug)]
pub(super) struct WindowSizeChanged;

impl std::fmt::Display for WindowSizeChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cambió el tamaño de la ventana")
    }
}

impl std::error::Error for WindowSizeChanged {}

pub(super) struct Capture {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    token: i64,
    rx: mpsc::Receiver<(Instant, u64, u64, Frame)>,
    overflow: Arc<AtomicU64>,
    native: ID3D11Device,
    size: (i32, i32),
    resized: Cell<CaptureSizeChange>,
    _apartment: Apartment,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        while let Ok(frame) = self.rx.try_recv() {
            drop(frame);
        }
        let _ = self.pool.Close();
    }
}

impl Capture {
    pub(super) fn new(
        hwnd: usize,
        adapter: u32,
        buffers: i32,
        interval_ms: Option<u32>,
        select: impl Fn(i64, u64) -> Option<u64> + Send + Sync + 'static,
    ) -> Result<Self> {
        use windows::{
            Foundation::TypedEventHandler,
            Graphics::{
                Capture::GraphicsCaptureItem,
                DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
            },
            Win32::{
                Foundation::{HMODULE, HWND},
                Graphics::{
                    Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
                    Direct3D11::{
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
                    },
                    Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1},
                },
                System::WinRT::{
                    Direct3D11::CreateDirect3D11DeviceFromDXGIDevice,
                    Graphics::Capture::IGraphicsCaptureItemInterop, RO_INIT_MULTITHREADED,
                    RoInitialize,
                },
            },
            core::{IInspectable, factory},
        };

        // SAFETY: el guard no es Send y libera WinRT en este mismo hilo.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        let apartment = Apartment(std::marker::PhantomData);
        // SAFETY: DXGI valida el índice, la salida del dispositivo vive durante
        // la llamada y el HWND sólo se pasa a la API de captura de Windows.
        let (device, item, native) = unsafe {
            let dxgi: IDXGIFactory1 = CreateDXGIFactory1()?;
            let gpu = dxgi.EnumAdapters1(adapter)?;
            let mut native = None;
            D3D11CreateDevice(
                &gpu,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut native),
                None,
                None,
            )?;
            let native = native.ok_or("falta D3D11")?;
            let dxgi_device: IDXGIDevice = native.cast()?;
            let device: IDirect3DDevice =
                CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)?.cast()?;
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = interop.CreateForWindow(HWND(hwnd as _))?;
            (device, item, native)
        };
        let size = item.Size()?;
        if size.Width <= 0 || size.Height <= 0 {
            return Err("ventana sin dimensiones válidas".into());
        }
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            buffers,
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        if let Some(ms) = interval_ms {
            session.SetMinUpdateInterval(windows::Foundation::TimeSpan {
                Duration: i64::from(ms) * 10_000,
            })?;
        }

        let (tx, rx) = mpsc::sync_channel(buffers as usize);
        let overflow = Arc::new(AtomicU64::new(0));
        let dropped = overflow.clone();
        // Filtrar en FrameArrived libera la textura sobrante antes de
        // despertar al hilo de vídeo o consultar ContentSize y GStreamer.
        let origin = std::sync::OnceLock::new();
        let token = pool.FrameArrived(&TypedEventHandler::<
            Direct3D11CaptureFramePool,
            IInspectable,
        >::new(move |sender, _| {
            if let Some(sender) = sender.as_ref()
                && let Ok(frame) = sender.TryGetNextFrame()
            {
                let frame = Frame(frame);
                let at = Instant::now();
                let t = frame.0.SystemRelativeTime()?;
                let first = *origin.get_or_init(|| at);
                let ns = at.saturating_duration_since(first).as_nanos() as u64;
                if let Some(pts) = select(t.Duration, ns)
                    && let Err(mpsc::TrySendError::Full(_)) = tx.try_send((first, ns, pts, frame))
                {
                    dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
            Ok(())
        }))?;

        Ok(Self {
            session,
            pool,
            token,
            rx,
            overflow,
            native,
            size: (size.Width, size.Height),
            resized: Cell::new(None),
            _apartment: apartment,
        })
    }

    pub(super) fn interval(&self) -> Option<i64> {
        self.session.MinUpdateInterval().ok().map(|t| t.Duration)
    }

    pub(super) fn set_interval(&self, ticks: i64) -> Result<()> {
        self.session
            .SetMinUpdateInterval(windows::Foundation::TimeSpan { Duration: ticks })?;
        if self.interval() != Some(ticks) {
            return Err("Windows no confirmó el intervalo de WGC".into());
        }
        Ok(())
    }

    pub(super) fn take_overflow(&self) -> u64 {
        self.overflow.swap(0, Ordering::Relaxed)
    }

    pub(super) fn start(&self) -> Result<()> {
        self.session.StartCapture()?;
        Ok(())
    }

    pub(super) fn receive(&self, timeout: Duration) -> Result<Option<(Instant, u64, u64, Frame)>> {
        match self.rx.recv_timeout(timeout) {
            Ok((first, ns, pts, frame)) => {
                let content = frame.0.ContentSize()?;
                let mut resized = self.resized.get();
                let decision = capture_size_decision(
                    &mut resized,
                    self.size,
                    (content.Width, content.Height),
                    Instant::now(),
                );
                self.resized.set(resized);
                match decision {
                    CaptureSize::Original => Ok(Some((first, ns, pts, frame))),
                    // Windows puede entregar dimensiones intermedias al
                    // restaurar. No alimentar el pipeline con esas texturas.
                    CaptureSize::Settling => Ok(None),
                    CaptureSize::Changed => Err(WindowSizeChanged.into()),
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(_) => Err("se cerró la entrega de WGC".into()),
        }
    }

    pub(super) fn attach(
        &self,
        pipeline: &gst::Pipeline,
        source: gst_app::AppSrc,
        fps: i32,
    ) -> Result<Bridge> {
        let native = &self.native;
        let (width, height) = self.size;
        let library = Library::open_already_loaded("gstd3d11-1.0-0.dll")?;
        // SAFETY: símbolos C de gstd3d11device.h y gstd3d11memory.h (>=1.22).
        // El plugin ya cargó esta DLL. El dispositivo vive durante toda la prueba.
        let (device, wrap) = unsafe {
            let mt: ID3D10Multithread = native.cast()?;
            let _ = mt.SetMultithreadProtected(true);
            let create = library.get::<WrapDevice>(b"gst_d3d11_device_new_wrapped\0")?;
            let raw = create(native.as_raw());
            if raw.is_null() {
                return Err("GStreamer rechazó el dispositivo D3D11".into());
            }
            let device: gst::Object = from_glib_full(raw);
            (
                device,
                *library.get::<WrapTexture>(b"gst_d3d11_allocator_alloc_wrapped\0")?,
            )
        };
        // El contexto nativo también publica adapter-luid para NVENC.
        // SAFETY: la función de GStreamer devuelve un GstContext propio.
        let context: gst::Context = unsafe {
            type NewContext =
                unsafe extern "C" fn(*mut gst::ffi::GstObject) -> *mut gst::ffi::GstContext;
            let create = library.get::<NewContext>(b"gst_d3d11_context_new\0")?;
            let raw = create(device.as_ptr());
            if raw.is_null() {
                return Err("falló el contexto D3D11".into());
            }
            from_glib_full(raw)
        };
        pipeline.set_context(&context);

        let caps = gst::Caps::builder("video/x-raw")
            .features(["memory:D3D11Memory"])
            .field("format", "BGRA")
            .field("width", width)
            .field("height", height)
            .field("framerate", gst::Fraction::new(fps, 1))
            .build();
        source.set_caps(Some(&caps));

        Ok(Bridge {
            source,
            device,
            size: (width as u32, height as u32),
            memory_size: 0,
            padded_stride: None,
            wrap,
            _library: library,
        })
    }
}

pub(super) struct Bridge {
    source: gst_app::AppSrc,
    device: gst::Object,
    size: (u32, u32),
    memory_size: usize,
    padded_stride: Option<i32>,
    wrap: WrapTexture,
    _library: Library,
}

impl Bridge {
    pub(super) fn push(&mut self, frame: Frame, pts: u64) -> Result<()> {
        let surface: IDirect3DDxgiInterfaceAccess = frame.0.Surface()?.cast()?;
        // SAFETY: la superficie procede del pool BGRA de este dispositivo.
        let texture: ID3D11Texture2D = unsafe { surface.GetInterface()? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        if (desc.Width, desc.Height) != self.size {
            return Err("cambió la textura de captura".into());
        }
        // Con tamaño 0 la biblioteca mide el pitch de CPU una sola vez.
        // GstMemory retiene la textura y devuelve el cuadro a WGC al liberarlo.
        let data = Box::into_raw(Box::new(frame)).cast();
        let memory: gst::Memory = unsafe {
            let raw = (self.wrap)(
                ptr::null_mut(),
                self.device.as_ptr(),
                texture.as_raw(),
                self.memory_size,
                data,
                release_frame,
            );
            if raw.is_null() {
                release_frame(data);
                return Err("no se pudo envolver la textura D3D11".into());
            }
            from_glib_full(raw)
        };
        if self.memory_size == 0 {
            self.memory_size = memory.size();
            self.padded_stride = bgra_padding(self.size, self.memory_size)?;
            log::info!(
                "WGC BGRA {:?}, bytes por fila con relleno={:?}",
                self.size,
                self.padded_stride
            );
        }
        let mut buffer = gst::Buffer::new();
        let writable = buffer.get_mut().unwrap();
        writable.append_memory(memory);
        // Sin escalado, d3d11convert puede pasar la textura original a
        // d3d11download. Las caps solas suponen filas de ancho × 4 bytes.
        if let Some(stride) = self.padded_stride {
            gstreamer_video::VideoMeta::add_full(
                writable,
                gstreamer_video::VideoFrameFlags::empty(),
                gstreamer_video::VideoFormat::Bgra,
                self.size.0,
                self.size.1,
                &[0],
                &[stride],
            )?;
        }
        writable.set_pts(gst::ClockTime::from_nseconds(pts));
        self.source.push_buffer(buffer)?;
        Ok(())
    }
}

// WGC entrega una sola textura BGRA de un plano. El tamaño medido por el
// allocator de D3D11 incluye el pitch de cada fila de la textura de lectura.
fn bgra_padding((width, height): (u32, u32), bytes: usize) -> Result<Option<i32>> {
    let row = bytes
        .checked_div(height as usize)
        .ok_or("altura WGC nula")?;
    let packed = (width as usize)
        .checked_mul(4)
        .ok_or("ancho WGC inválido")?;
    if packed == 0 || row < packed || row * height as usize != bytes || row % 4 != 0 {
        return Err("tamaño de textura BGRA incompatible con las filas WGC".into());
    }
    Ok((row != packed).then_some(i32::try_from(row)?))
}

#[test]
fn wgc_bgra_preserves_padded_rows_and_rejects_partial_buffers() {
    assert_eq!(bgra_padding((642, 392), 2816 * 392).unwrap(), Some(2816));
    assert_eq!(bgra_padding((1920, 1080), 7680 * 1080).unwrap(), None);
    assert!(bgra_padding((642, 392), 2560 * 392).is_err());
    assert!(bgra_padding((642, 392), 2816 * 392 - 1).is_err());
    assert!(bgra_padding((642, 0), 0).is_err());
}

#[test]
fn a_window_restore_ignores_temporary_sizes_and_resets_the_resize_timer() {
    let now = Instant::now();
    let size = (1920, 1200);
    let mut change = None;
    assert_eq!(capture_size_decision(&mut change, size, (640, 480), now), CaptureSize::Settling);
    assert_eq!(capture_size_decision(&mut change, size, (0, 0), now + Duration::from_millis(200)), CaptureSize::Settling);
    assert_eq!(capture_size_decision(&mut change, size, size, now + Duration::from_millis(450)), CaptureSize::Original);
    assert_eq!(capture_size_decision(&mut change, size, (640, 480), now + Duration::from_millis(500)), CaptureSize::Settling);
}

#[test]
fn a_stable_new_window_size_requests_a_new_native_pool() {
    let now = Instant::now();
    let size = (1920, 1200);
    let mut change = None;
    assert_eq!(capture_size_decision(&mut change, size, (1600, 900), now), CaptureSize::Settling);
    assert_eq!(capture_size_decision(&mut change, size, (1600, 900), now + Duration::from_millis(299)), CaptureSize::Settling);
    assert_eq!(capture_size_decision(&mut change, size, (1600, 900), now + Duration::from_millis(300)), CaptureSize::Changed);
}
