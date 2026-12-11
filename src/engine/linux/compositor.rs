//! Compositor de Linux: compone las escenas en la GPU con `wgpu` (Vulkan), la
//! misma librería que usa GPUI para pintar la ventana.
//!
//! Sigue el diseño del compositor Metal de macOS (`engine/compositor.rs`): cada
//! capa se dibuja directamente en los planos del frame de salida, Y y CbCr, con
//! alfa premultiplicado, así que el programa sale en NV12 (BT.709, rango de
//! vídeo) sin convertir después. El preview sale en BGRA, que es lo que pinta GPUI
//! en Linux. El shader es una traducción del de Metal: recorte, muestreo
//! Lanczos al reducir, máscara redondeada o circular, borde, sombra y máscara
//! de la persona.
//!
//! Todavía no dibuja textos, cuentas atrás, el chat ni las alertas de Twitch (en
//! macOS se rasterizan con AppKit): esas fuentes no se ven.

use super::gpu::Renderer;
use super::sys::{BufferPool, ColorMatrix, PixelBuffer};
use crate::config::{ChatHighlight, ChatMessage, ChatOverlayStyle, Countdown, Mask, Scene, SourceKind, TwitchAlert, contain};
use parking_lot::Mutex;
use platform::cv::format;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const SHADERS: &str = r#"
struct Uniforms {
    rect: vec4<f32>,   // esquinas en clip space: x0, y0 (arriba-izq), x1, y1 (abajo-der)
    color: vec4<f32>,  // color sólido (modo 0)
    decode: vec4<f32>, // y_offset, y_scale, c_scale, opacidad
    region: vec4<f32>, // parte visible de la textura (recorte): u0, v0, u1, v1
    modes: vec4<i32>,  // origen (0 color, 1 BGRA, 2 NV12), color origen (bit0 = BT.709, bit1 = Display P3),
                       // destino (0 = RGBA, 1 = Y, 2 = CbCr), flags destino (bit0 = 709, bit1 = rango vídeo)
    shape: vec4<f32>,  // forma en px de destino: ancho, alto, radio de las esquinas, grosor del borde
    quad: vec4<f32>,   // quad en px de destino: ancho, alto; sombra: desenfoque (px), opacidad
    border: vec4<f32>, // color del borde (rgb)
    fx: vec4<i32>,     // x: recortar a la forma, y: máscara de persona, z: capa de sombra, w: hay recorte de UV
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var tex0: texture_2d<f32>;
@group(0) @binding(2) var tex1: texture_2d<f32>;
@group(0) @binding(3) var person: texture_2d<f32>;
@group(0) @binding(4) var smp: sampler;

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) local: vec2<f32>,
};

@vertex
fn layer_vertex(@builtin(vertex_index) vid: u32) -> VertexOut {
    var unit = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    );
    let p = unit[vid];
    var out: VertexOut;
    out.position = vec4<f32>(mix(u.rect.x, u.rect.z, p.x), mix(u.rect.y, u.rect.w, p.y), 0.0, 1.0);
    out.uv = mix(u.region.xy, u.region.zw, p);
    out.local = p;
    return out;
}

// Mantiene la muestra dentro del recorte: el filtrado lineal no debe mezclar
// el texel vecino que queda fuera (aparecería como una línea en el borde).
fn inside(uv: vec2<f32>, size: vec2<f32>) -> vec2<f32> {
    if (u.fx.w == 0) {
        return uv;
    }
    let half_texel = 0.5 / size;
    let mid = (u.region.xy + u.region.zw) * 0.5;
    let lo = min(u.region.xy + half_texel, mid);
    let hi = max(u.region.zw - half_texel, mid);
    return clamp(uv, lo, hi);
}

// Muestreo nítido para reducciones >1,25×: filtro Lanczos-2 separable de 4×4
// taps en espacio de píxel de destino (como en Metal).
fn sample_filtered(t: texture_2d<f32>, uv: vec2<f32>) -> vec4<f32> {
    let size = vec2<f32>(textureDimensions(t));
    let dst_step = (u.region.zw - u.region.xy) / max(u.quad.xy, vec2<f32>(1.0));
    let scale = dst_step * size;
    if (max(scale.x, scale.y) <= 1.25) {
        return textureSampleLevel(t, smp, inside(uv, size), 0.0);
    }
    var off = array<f32, 4>(-1.25, -0.4167, 0.4167, 1.25);
    var w = array<f32, 4>(-0.0704, 0.5704, 0.5704, -0.0704);
    var sum = vec4<f32>(0.0);
    for (var j = 0; j < 4; j++) {
        var row = vec4<f32>(0.0);
        for (var i = 0; i < 4; i++) {
            let p = inside(uv + vec2<f32>(off[i], off[j]) * dst_step, size);
            row += textureSampleLevel(t, smp, p, 0.0) * w[i];
        }
        sum += row * w[j];
    }
    return sum;
}

fn sample_bgra(uv: vec2<f32>) -> vec4<f32> {
    var sum = saturate(sample_filtered(tex0, uv));
    return vec4<f32>(min(sum.rgb, vec3<f32>(sum.a)), sum.a);
}

// Distancia con signo (en px) al rectángulo redondeado centrado: negativa dentro.
fn rounded_box(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let r = clamp(radius, 0.0, min(half_size.x, half_size.y));
    let q = abs(p) - half_size + r;
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

// Máscara de la persona con contraste: lo dudoso desaparece y el borde se afila.
fn matte(uv: vec2<f32>) -> f32 {
    return smoothstep(0.3, 0.7, textureSampleLevel(person, smp, uv, 0.0).r);
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn linear_to_srgb(x: vec3<f32>) -> vec3<f32> {
    let c = saturate(x);
    return select(1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055, c * 12.92, c <= vec3<f32>(0.0031308));
}

// Convierte primarios Display P3 (D65) a sRGB / Rec. 709 en luz lineal.
fn p3_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let lin = srgb_to_linear(saturate(c));
    let out = vec3<f32>(
        1.2249401 * lin.r - 0.2249401 * lin.g,
        -0.0420569 * lin.r + 1.0420569 * lin.g,
        -0.0196376 * lin.r - 0.0786361 * lin.g + 1.0982737 * lin.b,
    );
    return linear_to_srgb(out);
}

fn to_target(rgb: vec3<f32>, alpha: f32) -> vec4<f32> {
    if (u.modes.z == 0) {
        return vec4<f32>(rgb, alpha);
    }
    let bt709 = (u.modes.w & 1) != 0;
    let video_range = (u.modes.w & 2) != 0;
    let k = select(vec3<f32>(0.299, 0.587, 0.114), vec3<f32>(0.2126, 0.7152, 0.0722), bt709);
    let luma = dot(k, rgb); // premultiplicada
    if (u.modes.z == 1) {
        let value = select(luma, (16.0 / 255.0) * alpha + luma * (219.0 / 255.0), video_range);
        return vec4<f32>(value, 0.0, 0.0, alpha);
    }
    let cb = (rgb.b - luma) / select(1.772, 1.8556, bt709);
    let cr = (rgb.r - luma) / select(1.402, 1.5748, bt709);
    let scale = select(1.0, 224.0 / 255.0, video_range);
    let center = select(0.5, 128.0 / 255.0, video_range);
    return vec4<f32>(center * alpha + cb * scale, center * alpha + cr * scale, 0.0, alpha);
}

@fragment
fn layer_fragment(in: VertexOut) -> @location(0) vec4<f32> {
    let opacity = u.decode.w;

    // Sombra: negro con la forma (o la silueta de la persona) desenfocada.
    if (u.fx.z == 1) {
        var a: f32;
        if (u.fx.y == 1) {
            let step = u.quad.z / max(u.quad.xy, vec2<f32>(1.0)) * (u.region.zw - u.region.xy);
            var sum = 0.0;
            for (var i = -1; i <= 1; i++) {
                for (var j = -1; j <= 1; j++) {
                    sum += matte(in.uv + vec2<f32>(f32(i), f32(j)) * step);
                }
            }
            a = sum / 9.0;
        } else {
            let p = (in.local - 0.5) * u.quad.xy;
            let d = rounded_box(p, u.shape.xy * 0.5, u.shape.z);
            let blur = max(u.quad.z, 0.5);
            a = 1.0 - smoothstep(-blur, blur, d);
        }
        return to_target(vec3<f32>(0.0), a * u.quad.w * opacity);
    }

    // Color premultiplicado de la capa.
    var rgb: vec3<f32>;
    var alpha: f32;
    if (u.modes.x == 0) {
        rgb = u.color.rgb * opacity;
        alpha = opacity;
    } else if (u.modes.x == 1) {
        var c = sample_bgra(in.uv); // ya premultiplicado
        if ((u.modes.y & 2) != 0 && c.a > 0.0001) {
            c = vec4<f32>(p3_to_srgb(c.rgb / c.a) * c.a, c.a);
        }
        rgb = c.rgb * opacity;
        alpha = c.a * opacity;
    } else {
        let y = (saturate(sample_filtered(tex0, in.uv).r) - u.decode.x) * u.decode.y;
        let c_center = select(0.5, 128.0 / 255.0, u.decode.x > 0.0);
        let c = (saturate(sample_filtered(tex1, in.uv).rg) - c_center) * u.decode.z;
        var v: vec3<f32>;
        if ((u.modes.y & 1) != 0) {
            v = vec3<f32>(y + 1.5748 * c.y, y - 0.1873 * c.x - 0.4681 * c.y, y + 1.8556 * c.x);
        } else {
            v = vec3<f32>(y + 1.402 * c.y, y - 0.3441 * c.x - 0.7141 * c.y, y + 1.772 * c.x);
        }
        if ((u.modes.y & 2) != 0) {
            v = p3_to_srgb(v);
        }
        rgb = saturate(v) * opacity;
        alpha = opacity;
    }

    // Quitar el fondo: la máscara deja sólo a la persona.
    if (u.fx.y == 1) {
        let m = matte(in.uv);
        rgb *= m;
        alpha *= m;
    }

    // Máscara redondeada o circular y borde (antialias de 1 px).
    if (u.fx.x == 1) {
        let p = (in.local - 0.5) * u.quad.xy;
        let d = rounded_box(p, u.shape.xy * 0.5, u.shape.z);
        let outer = saturate(0.5 - d);
        let bw = u.shape.w;
        if (bw > 0.0) {
            let inner = saturate(0.5 - (d + bw));
            let ring = outer - inner;
            rgb = rgb * inner + u.border.rgb * ring * opacity;
            alpha = alpha * inner + ring * opacity;
        } else {
            rgb *= outer;
            alpha *= outer;
        }
    }
    return to_target(rgb, alpha);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    rect: [f32; 4],
    color: [f32; 4],
    decode: [f32; 4],
    region: [f32; 4],
    modes: [i32; 4],
    shape: [f32; 4],
    quad: [f32; 4],
    border: [f32; 4],
    fx: [i32; 4],
}

/// Plano de destino de una pasada.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Plane {
    Rgba = 0,
    Y = 1,
    CbCr = 2,
}

// ---------- Recursos compartidos ----------

/// Dispositivo, cola y pipelines, compartidos por los lienzos (el nombre es el
/// del tipo equivalente de macOS, para que el motor sea el mismo).
#[derive(Clone)]
pub struct MetalResources(Arc<Gpu>);

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    name: String,
    layout: wgpu::BindGroupLayout,
    /// Un pipeline por formato de destino: BGRA (preview), R8 (Y) y RG8 (CbCr).
    pipelines: [wgpu::RenderPipeline; 3],
    sampler: wgpu::Sampler,
    /// Textura de 1×1 para las entradas que una capa no usa.
    dummy: wgpu::TextureView,
    uniform_align: u64,
}

const PREVIEW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

/// Cerrojo de salida de la GPU. El hilo de composición usa la GPU con un
/// `gpu_section` en la mano; al terminar el proceso, un gancho de salida (que
/// corre antes que los destructores del controlador) espera a que acabe lo que
/// está en curso y cierra el paso. Sin esto, un hilo que aún compone o suelta
/// texturas mientras el controlador de NVIDIA se desmonta tira el proceso al salir.
static GPU_GATE: parking_lot::RwLock<()> = parking_lot::RwLock::new(());
static EXITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Permiso para usar la GPU; `None` si el proceso está terminando.
pub fn gpu_section() -> Option<parking_lot::RwLockReadGuard<'static, ()>> {
    use std::sync::atomic::Ordering;
    if EXITING.load(Ordering::Acquire) {
        return None;
    }
    let guard = GPU_GATE.read();
    (!EXITING.load(Ordering::Acquire)).then_some(guard)
}

fn close_gpu_gate() {
    EXITING.store(true, std::sync::atomic::Ordering::Release);
    // Espera a lo que esté en curso (un frame) y suelta en el acto: basta con
    // haberlo esperado. Si algo se colgó, se sale igual al cabo de un segundo.
    drop(GPU_GATE.try_write_for(std::time::Duration::from_secs(1)));
}

impl MetalResources {
    /// El dispositivo de la GPU, uno para todo el proceso (los compositores lo
    /// comparten). Usa la GPU dedicada si la hay (la de NVENC);
    /// `MIDULIVE_GPU=integrated` prefiere la integrada (gasta menos batería).
    ///
    /// No se destruye nunca: al soltar la instancia de Vulkan, el cargador
    /// descarga el controlador y el de NVIDIA corrompe la memoria al desmontarse
    /// con sus hilos aún vivos. Abrirlo una vez además ahorra memoria de GPU.
    pub fn prepare() -> Option<Self> {
        static SHARED: Mutex<Option<Arc<Gpu>>> = Mutex::new(None);
        let mut shared = SHARED.lock();
        if let Some(gpu) = shared.as_ref() {
            return Some(Self(gpu.clone()));
        }
        let gpu = Arc::new(Self::open()?);
        *shared = Some(gpu.clone());
        Some(Self(gpu))
    }

    fn open() -> Option<Gpu> {
        let low_power = std::env::var("MIDULIVE_GPU").is_ok_and(|v| v.eq_ignore_ascii_case("integrated"));
        // Vulkan; OpenGL sólo si no hay (abrir EGL sin usarlo deja errores al salir).
        let (instance, adapter) = [wgpu::Backends::VULKAN, wgpu::Backends::GL]
            .into_iter()
            .find_map(|backends| {
                let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                    backends,
                    ..wgpu::InstanceDescriptor::new_without_display_handle_from_env()
                });
                let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: if low_power { wgpu::PowerPreference::LowPower } else { wgpu::PowerPreference::HighPerformance },
                    force_fallback_adapter: false,
                    compatible_surface: None,
                    ..Default::default()
                }))
                .inspect_err(|e| log::info!("Sin GPU {backends:?} para el compositor: {e}"))
                .ok()?;
                Some((instance, adapter))
            })
            .or_else(|| {
                log::warn!("Ninguna GPU para el compositor");
                None
            })?;
        // Después de cargar el controlador: el gancho corre antes que sus destructores.
        static HOOK: std::sync::Once = std::sync::Once::new();
        HOOK.call_once(|| platform::process::at_exit(close_gpu_gate));
        let info = adapter.get_info();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("midulive-compositor"),
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            ..Default::default()
        }))
        .inspect_err(|e| log::warn!("No se pudo abrir la GPU {} para el compositor: {e}", info.name))
        .ok()?;
        let name = format!("{} ({:?})", info.name, info.backend);
        log::info!("Compositor en la GPU: {name}");
        // La instancia tampoco se suelta (ver `prepare`).
        std::mem::forget(instance);
        Some(Gpu::new(device, queue, name))
    }
}

impl Gpu {
    fn new(device: wgpu::Device, queue: wgpu::Queue, name: String) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("midulive-layers"),
            source: wgpu::ShaderSource::Wgsl(SHADERS.into()),
        });
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("midulive-layer"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(size_of::<Uniforms>() as u64),
                    },
                    count: None,
                },
                texture_entry(1),
                texture_entry(2),
                texture_entry(3),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("midulive-layers"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        // Alfa premultiplicado: destino = origen + destino × (1 − alfa de origen).
        let blend = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        };
        let pipeline = |target: wgpu::TextureFormat| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("midulive-layers"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("layer_vertex"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("layer_fragment"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: target,
                        blend: Some(wgpu::BlendState { color: blend, alpha: blend }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let pipelines =
            [pipeline(PREVIEW_FORMAT), pipeline(wgpu::TextureFormat::R8Unorm), pipeline(wgpu::TextureFormat::Rg8Unorm)];
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("midulive-linear"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let dummy = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("midulive-dummy"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let uniform_align = u64::from(device.limits().min_uniform_buffer_offset_alignment).max(size_of::<Uniforms>() as u64);
        Self { device, queue, name, layout, pipelines, sampler, dummy, uniform_align }
    }

    fn pipeline(&self, plane: Plane) -> &wgpu::RenderPipeline {
        &self.pipelines[plane as usize]
    }
}

// ---------- Capas ----------

/// Frame de una fuente y, si se le quita el fondo, la máscara de la persona.
pub struct SourceFrame {
    pub frame: PixelBuffer,
    pub person: Option<PixelBuffer>,
}

/// Planos ya en la GPU de un render anterior (para los fundidos).
#[derive(Clone)]
struct RenderedPlanes {
    views: Arc<Vec<wgpu::TextureView>>,
    /// NV12 del programa (BT.709, rango de vídeo) o BGRA del preview.
    rgba: bool,
}

#[derive(Clone)]
enum LayerContent {
    Color(u32),
    Frame(PixelBuffer),
    Rendered(RenderedPlanes),
}

/// Forma a la que se recorta una capa (px de lienzo).
#[derive(Clone, Copy)]
struct Shape {
    w: f32,
    h: f32,
    radius: f32,
    border: f32,
    border_rgb: u32,
}

#[derive(Clone, Default)]
struct LayerFx {
    /// Máscara de la persona (quitar el fondo).
    person: Option<PixelBuffer>,
    /// Recorta a esta forma (y dibuja su borde).
    shape: Option<Shape>,
    /// Capa de sombra: desenfoque (px de lienzo) y opacidad.
    shadow: Option<(f32, f32)>,
}

/// Una capa ya resuelta: contenido + rectángulo de destino en coordenadas de lienzo.
#[derive(Clone)]
pub struct Layer {
    content: LayerContent,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    opacity: f32,
    /// Parte del contenido que se dibuja (u0, v0, u1, v1).
    region: [f32; 4],
    fx: LayerFx,
}

const FULL_REGION: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// Dónde se renderiza: la salida de programa o el preview (a su tamaño en pantalla).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Program,
    Preview(u32, u32),
}

/// Capas que sólo van a Twitch, para ponerlas encima del frame común.
pub struct TwitchLayers {
    pub layers: Vec<Layer>,
    pub preview_only: bool,
}

// ---------- Imágenes de archivo ----------

/// Imágenes de archivo, compartidas entre lienzos y decodificadas en otro hilo.
#[derive(Default)]
struct ImageCache {
    entries: Mutex<HashMap<u64, ImageEntry>>,
    /// Sube cada vez que termina de cargarse una imagen.
    loaded_seq: AtomicU64,
}

struct ImageEntry {
    path: String,
    image: Option<PixelBuffer>,
    loading: Option<std::sync::mpsc::Receiver<Option<PixelBuffer>>>,
}

/// Decodifica una imagen a BGRA premultiplicado.
fn load_image(path: &str) -> Option<PixelBuffer> {
    let rgba = image::open(path).inspect_err(|e| log::warn!("No se pudo abrir la imagen {path}: {e}")).ok()?.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut out = BufferPool::new(w, h, format::BGRA, ColorMatrix::Bt709)?.next_mut()?;
    {
        let mut lock = out.lock()?;
        let plane = lock.plane_mut(0)?;
        for (y, row) in rgba.rows().enumerate() {
            let dst = &mut plane.data[y * plane.stride..y * plane.stride + w as usize * 4];
            for (px, out) in row.zip(dst.as_chunks_mut::<4>().0) {
                let [r, g, b, a] = px.0;
                let pm = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
                out.copy_from_slice(&[pm(b), pm(g), pm(r), a]);
            }
        }
    }
    Some(out.into_shared())
}

/// Tamaño de una imagen en disco (sin decodificarla).
pub fn image_size(path: &str) -> Option<(f32, f32)> {
    image::image_dimensions(path).ok().map(|(w, h)| (w as f32, h as f32))
}

/// Tamaño de la tarjeta del chat (todavía no se rasteriza texto en Linux).
pub fn chat_size(_chat: &ChatHighlight, _style: &ChatOverlayStyle, _max_width: f32) -> Option<(f32, f32)> {
    None
}

/// Tamaño de la caja de una cuenta atrás (todavía no se rasteriza texto en Linux).
pub fn countdown_size(_countdown: &Countdown) -> Option<(f32, f32)> {
    None
}

// ---------- Texturas ----------

/// Un buffer ya subido a la GPU.
struct Uploaded {
    /// Mantiene vivo el buffer: su `id` no se reutiliza mientras esté aquí.
    _buffer: PixelBuffer,
    views: Vec<wgpu::TextureView>,
    textures: Vec<wgpu::Texture>,
    /// Último render que lo usó.
    used: u64,
}

/// Texturas sueltas para reutilizar, por tamaño y formato.
#[derive(Default)]
struct TexturePool {
    free: HashMap<(u32, u32, wgpu::TextureFormat, bool), Vec<wgpu::Texture>>,
}

impl TexturePool {
    fn get(&mut self, gpu: &Gpu, (w, h): (u32, u32), format: wgpu::TextureFormat, target: bool) -> wgpu::Texture {
        if let Some(texture) = self.free.get_mut(&(w, h, format, target)).and_then(Vec::pop) {
            return texture;
        }
        let usage = if target {
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC
        } else {
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST
        };
        gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(if target { "midulive-target" } else { "midulive-source" }),
            size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    }

    fn put(&mut self, texture: wgpu::Texture) {
        let target = texture.usage().contains(wgpu::TextureUsages::RENDER_ATTACHMENT);
        let list = self.free.entry((texture.width(), texture.height(), texture.format(), target)).or_default();
        // No acumula más de las que se usan a la vez.
        if list.len() < 6 {
            list.push(texture);
        }
    }

    fn clear(&mut self) {
        self.free.clear();
    }
}

/// Lectura de un plano de vuelta a la CPU.
struct Readback {
    buffer: wgpu::Buffer,
    padded_row: u32,
    row_bytes: u32,
    rows: u32,
}

/// Un render enviado a la GPU y pendiente de terminar.
pub struct PendingRender {
    submission: wgpu::SubmissionIndex,
    output: (Vec<Readback>, Target),
    preview: Option<(Vec<Readback>, (u32, u32))>,
    /// Texturas de destino que vuelven al pool al terminar.
    targets: Vec<wgpu::Texture>,
}

/// Planos de destino de un render: NV12 (Y y CbCr) o BGRA.
struct Targets {
    textures: Vec<wgpu::Texture>,
    views: Vec<wgpu::TextureView>,
    rgba: bool,
}

// ---------- Compositor ----------

pub struct Compositor {
    gpu: Arc<Gpu>,
    canvas: (u32, u32),
    /// Dónde está el mensaje del chat en el lienzo.
    pub chat_rect: Option<(f32, f32, f32, f32)>,
    /// Tamaño propio de cada fuente (id → ancho, alto).
    pub native_sizes: HashMap<u64, (f32, f32)>,
    sizes_changed: bool,
    images: Arc<ImageCache>,
    seen_loaded_seq: u64,
    uploads: HashMap<usize, Uploaded>,
    textures: TexturePool,
    staging: Vec<wgpu::Buffer>,
    program_pool: Option<BufferPool>,
    preview_pool: Option<BufferPool>,
    renders: u64,
}

impl Compositor {
    pub fn new(resources: MetalResources) -> Self {
        Self {
            gpu: resources.0,
            canvas: (1920, 1080),
            chat_rect: None,
            native_sizes: HashMap::new(),
            sizes_changed: false,
            images: Arc::default(),
            seen_loaded_seq: 0,
            uploads: HashMap::new(),
            textures: TexturePool::default(),
            staging: Vec::new(),
            program_pool: None,
            preview_pool: None,
            renders: 0,
        }
    }

    pub fn renderer(&self) -> Renderer {
        Renderer::Metal { name: self.gpu.name.clone(), registry_id: 0 }
    }

    pub fn set_canvas(&mut self, width: u32, height: u32) {
        self.canvas = (width.max(2) & !1, height.max(2) & !1);
    }

    pub fn release_unused_pools(&mut self, program: bool, preview: bool) {
        if program {
            self.program_pool = None;
        }
        if preview {
            self.preview_pool = None;
        }
        self.textures.clear();
        self.staging.clear();
    }

    pub fn finish_transition(&self) {}

    /// Comparte la caché de imágenes con otro lienzo (se decodifican una vez).
    pub fn share_images(&mut self, other: &Compositor) {
        self.images = other.images.clone();
    }

    pub fn clear_images(&self) {
        self.images.entries.lock().clear();
    }

    pub fn retain_sources(&mut self, keep: &HashMap<u64, bool>, _chat: Option<Arc<ChatHighlight>>) {
        self.images.entries.lock().retain(|id, _| keep.contains_key(id));
    }

    pub fn take_sizes_changed(&mut self) -> bool {
        std::mem::take(&mut self.sizes_changed)
    }

    fn note_size(&mut self, id: u64, size: (f32, f32)) {
        if self.native_sizes.insert(id, size) != Some(size) {
            self.sizes_changed = true;
        }
    }

    pub fn compose_at(
        &mut self,
        scene: &Scene,
        _now_ms: u64,
        mut frame_for: impl FnMut(usize) -> Option<SourceFrame>,
    ) -> Vec<Layer> {
        self.seen_loaded_seq = self.images.loaded_seq.load(Ordering::Relaxed);
        self.chat_rect = None;
        let mut layers = Vec::with_capacity(scene.sources.len());
        for (index, source) in scene.sources.iter().enumerate() {
            if !source.visible || source.w < 1.0 || source.h < 1.0 || source.opacity <= 0.001 {
                continue;
            }
            let frame = match &source.kind {
                SourceKind::Color { rgb } => {
                    self.note_size(source.id, (source.w, source.h));
                    layers.push(Layer {
                        content: LayerContent::Color(*rgb),
                        x: source.x,
                        y: source.y,
                        w: source.w,
                        h: source.h,
                        opacity: source.opacity,
                        region: FULL_REGION,
                        fx: LayerFx::default(),
                    });
                    continue;
                }
                SourceKind::Image { path } => self.file_image(source.id, path).map(|image| (image, None)),
                SourceKind::Display { .. }
                | SourceKind::Window { .. }
                | SourceKind::Camera { .. }
                | SourceKind::Video { .. }
                | SourceKind::Browser(_) => frame_for(index).map(|s| (s.frame, s.person)),
                // Textos, cuentas atrás, chat y alertas: todavía sin rasterizar en Linux.
                _ => continue,
            };
            let Some((frame, person)) = frame else { continue };
            let (iw, ih) = (frame.width() as f32, frame.height() as f32);
            if iw < 1.0 || ih < 1.0 {
                continue;
            }
            // Se guarda el tamaño sin recortar: es la referencia del recorte.
            self.note_size(source.id, (iw, ih));
            // "Contain": la parte visible nunca se deforma dentro de su rectángulo.
            let ((x, y, w, h), _) = contain(source.rect(), source.crop.visible((iw, ih)));
            let region = source.crop.uv((iw, ih));
            let effects = &source.effects;
            let person = person.filter(|_| effects.remove_background);
            let radius = match effects.mask {
                Mask::None => 0.0,
                Mask::Rounded => effects.radius.max(0.0),
                Mask::Circle => 1.0e6,
            };
            let border = effects.border_width.clamp(0.0, w.min(h) / 2.0);
            // El círculo es de verdad un círculo, centrado en la imagen (no una cápsula).
            let (shape_w, shape_h) = if effects.mask == Mask::Circle { (w.min(h), w.min(h)) } else { (w, h) };
            let shape = Shape { w: shape_w, h: shape_h, radius, border, border_rgb: effects.border_rgb };
            if effects.shadow {
                let blur = (w.min(h) * 0.05).clamp(6.0, 48.0);
                let dy = blur * 0.45;
                let (sx, sy, sw, sh) = if person.is_some() {
                    (x, y + dy, w, h)
                } else {
                    (x - blur * 1.5, y - blur * 1.5 + dy, w + blur * 3.0, h + blur * 3.0)
                };
                layers.push(Layer {
                    content: LayerContent::Color(0),
                    x: sx,
                    y: sy,
                    w: sw,
                    h: sh,
                    opacity: source.opacity,
                    region,
                    fx: LayerFx { person: person.clone(), shape: Some(shape), shadow: Some((blur, 0.5)) },
                });
            }
            let shaped = effects.mask != Mask::None || border > 0.0;
            layers.push(Layer {
                content: LayerContent::Frame(frame),
                x,
                y,
                w,
                h,
                opacity: source.opacity,
                region,
                fx: LayerFx { person, shape: shaped.then_some(shape), shadow: None },
            });
        }
        layers
    }

    /// Imagen de archivo: se decodifica en otro hilo y, mientras tanto, no se dibuja.
    fn file_image(&mut self, id: u64, path: &str) -> Option<PixelBuffer> {
        let mut entries = self.images.entries.lock();
        let entry = entries.entry(id).or_insert_with(|| ImageEntry { path: String::new(), image: None, loading: None });
        if entry.path != path {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let owned = path.to_string();
            std::thread::Builder::new()
                .name("midulive-image".into())
                .spawn(move || {
                    let _ = tx.send(load_image(&owned));
                })
                .ok()?;
            *entry = ImageEntry { path: path.to_string(), image: None, loading: Some(rx) };
        }
        if let Some(loading) = &entry.loading {
            match loading.try_recv() {
                Ok(image) => {
                    entry.image = image;
                    entry.loading = None;
                    self.images.loaded_seq.fetch_add(1, Ordering::Relaxed);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => entry.loading = None,
            }
        }
        entry.image.clone()
    }

    pub fn waiting_for_images(&self) -> bool {
        self.images.entries.lock().values().any(|e| e.loading.is_some())
    }

    pub fn has_fresh_images(&self) -> bool {
        self.images.loaded_seq.load(Ordering::Relaxed) != self.seen_loaded_seq
    }

    pub fn set_clock(&mut self, _tick: std::time::Instant) {}

    pub fn animating(&self) -> bool {
        false
    }

    pub fn update_feeds(&mut self, _messages: &Arc<Vec<ChatMessage>>, _live: bool) -> bool {
        false
    }

    pub fn needs_chat_settle(&self) -> bool {
        false
    }

    // ---------- Render ----------

    pub fn render(&mut self, layers: &[Layer], target: Target) -> Option<PixelBuffer> {
        self.render_frame(layers, target, None).map(|(frame, _)| frame)
    }

    pub fn render_frame(
        &mut self,
        layers: &[Layer],
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        let pending = self.submit_frame(layers, target, preview_size)?;
        self.complete_render(pending)
    }

    pub fn submit_frame(
        &mut self,
        layers: &[Layer],
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        let mut used = Vec::new();
        let targets = self.encode_layers(layers, target, &mut encoder)?;
        let pending = self.finish(targets, target, preview_size, encoder, &mut used);
        Some(pending)
    }

    #[cfg(test)]
    pub fn render_transition(
        &mut self,
        first: &[Layer],
        second: Option<&[Layer]>,
        opacity: f32,
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        let pending = self.submit_transition(first, second, opacity, target, preview_size)?;
        self.complete_render(pending)
    }

    /// Fundido: las dos escenas se componen por separado y luego se mezclan.
    pub fn submit_transition(
        &mut self,
        first: &[Layer],
        second: Option<&[Layer]>,
        opacity: f32,
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        let mut used = Vec::new();
        let first_targets = self.encode_layers(first, target, &mut encoder)?;
        let second_targets = match second {
            Some(layers) => Some(self.encode_layers(layers, target, &mut encoder)?),
            None => None,
        };
        let rendered = |t: &Targets| LayerContent::Rendered(RenderedPlanes { views: Arc::new(t.views.clone()), rgba: t.rgba });
        let mut layers = vec![self.full_canvas_layer(rendered(&first_targets), if second_targets.is_some() { 1.0 } else { opacity })];
        if let Some(second) = &second_targets {
            layers.push(self.full_canvas_layer(rendered(second), opacity));
        }
        let mixed = self.encode_layers(&layers, target, &mut encoder)?;
        used.extend(first_targets.textures);
        used.extend(second_targets.into_iter().flat_map(|t| t.textures));
        Some(self.finish(mixed, target, preview_size, encoder, &mut used))
    }

    /// Lee el resultado (y, si se pide, un preview reducido) y envía el trabajo a la GPU.
    fn finish(
        &mut self,
        targets: Targets,
        target: Target,
        preview_size: Option<(u32, u32)>,
        mut encoder: wgpu::CommandEncoder,
        used: &mut Vec<wgpu::Texture>,
    ) -> PendingRender {
        let preview = preview_size.and_then(|(w, h)| {
            let size = even_size(w, h);
            let layer = self.full_canvas_layer(
                LayerContent::Rendered(RenderedPlanes { views: Arc::new(targets.views.clone()), rgba: targets.rgba }),
                1.0,
            );
            let small = self.encode_layers(&[layer], Target::Preview(size.0, size.1), &mut encoder)?;
            let readback = self.read_planes(&small, &mut encoder);
            used.extend(small.textures);
            Some((readback, size))
        });
        let output = (self.read_planes(&targets, &mut encoder), target);
        used.extend(targets.textures);
        let submission = self.gpu.queue.submit([encoder.finish()]);
        PendingRender { submission, output, preview, targets: std::mem::take(used) }
    }

    pub fn complete_render(&mut self, pending: PendingRender) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        let PendingRender { submission, output, preview, targets } = pending;
        let mut all: Vec<&Readback> = output.0.iter().collect();
        if let Some((planes, _)) = &preview {
            all.extend(planes.iter());
        }
        let (tx, rx) = std::sync::mpsc::channel();
        for readback in &all {
            let tx = tx.clone();
            readback.buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                let _ = tx.send(r.is_ok());
            });
        }
        drop(tx);
        let waited = self.gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: None });
        let mapped = waited.is_ok() && rx.iter().take(all.len()).filter(|ok| *ok).count() == all.len();
        let frame = mapped.then(|| self.copy_out(&output.0, output.1)).flatten();
        let preview = preview.and_then(|(planes, (w, h))| {
            let out = mapped.then(|| self.copy_out(&planes, Target::Preview(w, h))).flatten();
            self.recycle(planes);
            out
        });
        self.recycle(output.0);
        for texture in targets {
            self.textures.put(texture);
        }
        self.renders += 1;
        // Las texturas de frames que ya no se usan vuelven al pool.
        let renders = self.renders;
        let stale: Vec<usize> = self.uploads.iter().filter(|(_, u)| renders - u.used > 2).map(|(k, _)| *k).collect();
        for key in stale {
            if let Some(upload) = self.uploads.remove(&key) {
                for texture in upload.textures {
                    self.textures.put(texture);
                }
            }
        }
        frame.map(|frame| (frame, preview))
    }

    fn recycle(&mut self, planes: Vec<Readback>) {
        for readback in planes {
            readback.buffer.unmap();
            if self.staging.len() < 8 {
                self.staging.push(readback.buffer);
            }
        }
    }

    /// Copia los planos leídos a un buffer de la app.
    fn copy_out(&mut self, planes: &[Readback], target: Target) -> Option<PixelBuffer> {
        let (w, h, pool) = match target {
            Target::Program => (self.canvas.0, self.canvas.1, &mut self.program_pool),
            Target::Preview(w, h) => {
                let (w, h) = even_size(w, h);
                (w, h, &mut self.preview_pool)
            }
        };
        let pixel_format = if target == Target::Program { format::NV12_VIDEO } else { format::BGRA };
        if pool.as_ref().is_none_or(|p| (p.width, p.height) != (w, h)) {
            *pool = BufferPool::new(w, h, pixel_format, ColorMatrix::Bt709);
        }
        let mut out = pool.as_ref()?.next_mut()?;
        {
            let mut lock = out.lock()?;
            for (index, readback) in planes.iter().enumerate() {
                let data = readback.buffer.slice(..).get_mapped_range().ok()?;
                let plane = lock.plane_mut(index)?;
                let row = (readback.row_bytes as usize).min(plane.stride);
                for y in 0..(readback.rows as usize).min(plane.height) {
                    let src = y * readback.padded_row as usize;
                    plane.data[y * plane.stride..y * plane.stride + row].copy_from_slice(&data[src..src + row]);
                }
            }
        }
        Some(out.into_shared())
    }

    /// Copia cada plano de destino a un buffer legible desde la CPU.
    fn read_planes(&mut self, targets: &Targets, encoder: &mut wgpu::CommandEncoder) -> Vec<Readback> {
        targets
            .textures
            .iter()
            .map(|texture| {
                let bytes_per_pixel = texture.format().block_copy_size(None).unwrap_or(4);
                let row_bytes = texture.width() * bytes_per_pixel;
                let padded_row = row_bytes.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
                let size = u64::from(padded_row) * u64::from(texture.height());
                let buffer = match self.staging.iter().position(|b| b.size() == size) {
                    Some(i) => self.staging.swap_remove(i),
                    None => self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("midulive-readback"),
                        size,
                        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                        mapped_at_creation: false,
                    }),
                };
                encoder.copy_texture_to_buffer(
                    texture.as_image_copy(),
                    wgpu::TexelCopyBufferInfo {
                        buffer: &buffer,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(padded_row),
                            rows_per_image: Some(texture.height()),
                        },
                    },
                    texture.size(),
                );
                Readback { buffer, padded_row, row_bytes, rows: texture.height() }
            })
            .collect()
    }

    /// Dibuja las capas en planos nuevos del tamaño de `target`.
    fn encode_layers(&mut self, layers: &[Layer], target: Target, encoder: &mut wgpu::CommandEncoder) -> Option<Targets> {
        let gpu = self.gpu.clone();
        let (size, rgba) = match target {
            Target::Program => (self.canvas, false),
            Target::Preview(w, h) => (even_size(w, h), true),
        };
        let textures = if rgba {
            vec![self.textures.get(&gpu, size, PREVIEW_FORMAT, true)]
        } else {
            vec![
                self.textures.get(&gpu, size, wgpu::TextureFormat::R8Unorm, true),
                self.textures.get(&gpu, (size.0 / 2, size.1 / 2), wgpu::TextureFormat::Rg8Unorm, true),
            ]
        };
        let views: Vec<wgpu::TextureView> = textures.iter().map(|t| t.create_view(&Default::default())).collect();
        let planes: &[Plane] = if rgba { &[Plane::Rgba] } else { &[Plane::Y, Plane::CbCr] };

        // Uniforms de cada capa en cada plano, en un solo buffer con desplazamientos.
        let mut bytes = Vec::new();
        let mut groups = Vec::with_capacity(layers.len());
        for layer in layers {
            let Some((group_views, base)) = self.layer_inputs(layer) else {
                groups.push(None);
                continue;
            };
            let mut offsets = Vec::with_capacity(planes.len());
            for (plane, view) in planes.iter().zip(&views) {
                let target_size = (view.texture().width(), view.texture().height());
                let uniforms = self.uniforms_for(layer, base, *plane, target_size);
                offsets.push(bytes.len() as u32);
                bytes.extend_from_slice(bytemuck::bytes_of(&uniforms));
                bytes.resize(bytes.len().next_multiple_of(gpu.uniform_align as usize), 0);
            }
            groups.push(Some((group_views, offsets)));
        }
        // Cada render lleva su propio buffer de uniforms: un fundido o un preview
        // del mismo envío no pisan los de otro.
        let uniform_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("midulive-uniforms"),
            size: (bytes.len() as u64).max(gpu.uniform_align),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        if !bytes.is_empty() {
            gpu.queue.write_buffer(&uniform_buffer, 0, &bytes);
        }
        let bind_groups: Vec<Option<(wgpu::BindGroup, Vec<u32>)>> = groups
            .into_iter()
            .map(|group| {
                let (inputs, offsets) = group?;
                let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("midulive-layer"),
                    layout: &gpu.layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                buffer: &uniform_buffer,
                                offset: 0,
                                size: wgpu::BufferSize::new(size_of::<Uniforms>() as u64),
                            }),
                        },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(inputs[0].as_ref().unwrap_or(&gpu.dummy)) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(inputs[1].as_ref().unwrap_or(&gpu.dummy)) },
                        wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(inputs[2].as_ref().unwrap_or(&gpu.dummy)) },
                        wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&gpu.sampler) },
                    ],
                });
                Some((bind, offsets))
            })
            .collect();

        for (index, (plane, view)) in planes.iter().zip(&views).enumerate() {
            // Fondo negro: en NV12 de rango de vídeo, Y = 16 y CbCr = 128.
            let clear = match plane {
                Plane::Rgba => wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 },
                Plane::Y => wgpu::Color { r: 16.0 / 255.0, g: 0.0, b: 0.0, a: 1.0 },
                Plane::CbCr => wgpu::Color { r: 128.0 / 255.0, g: 128.0 / 255.0, b: 0.0, a: 1.0 },
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("midulive-compose"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(gpu.pipeline(*plane));
            for (bind, offsets) in bind_groups.iter().flatten() {
                pass.set_bind_group(0, bind, &[offsets[index]]);
                pass.draw(0..6, 0..1);
            }
        }
        Some(Targets { textures, views, rgba })
    }

    /// Texturas de entrada de una capa (tex0, tex1, persona) y sus uniforms de origen.
    fn layer_inputs(&mut self, layer: &Layer) -> Option<([Option<wgpu::TextureView>; 3], Uniforms)> {
        let mut base = Uniforms {
            decode: [0.0, 1.0, 1.0, layer.opacity],
            region: layer.region,
            ..Default::default()
        };
        let mut inputs: [Option<wgpu::TextureView>; 3] = [None, None, None];
        match &layer.content {
            LayerContent::Color(rgb) => {
                base.color = [((rgb >> 16) & 255) as f32 / 255.0, ((rgb >> 8) & 255) as f32 / 255.0, (rgb & 255) as f32 / 255.0, 1.0];
            }
            LayerContent::Frame(frame) => {
                let views = self.upload(frame)?;
                match frame.pixel_format() {
                    format::BGRA => base.modes[0] = 1,
                    format::NV12_VIDEO | format::NV12_FULL => {
                        set_nv12(&mut base, frame.is_bt601(), frame.pixel_format() == format::NV12_VIDEO);
                    }
                    _ => return None,
                }
                base.modes[1] |= i32::from(frame.is_p3()) << 1;
                inputs[0] = views.first().cloned();
                inputs[1] = views.get(1).cloned();
            }
            LayerContent::Rendered(planes) => {
                if planes.rgba {
                    base.modes[0] = 1;
                } else {
                    set_nv12(&mut base, false, true);
                }
                inputs[0] = planes.views.first().cloned();
                inputs[1] = planes.views.get(1).cloned();
            }
        }
        if let Some(person) = &layer.fx.person {
            inputs[2] = self.upload(person)?.first().cloned();
            base.fx[1] = 1;
        }
        base.fx[3] = i32::from(layer.region != FULL_REGION);
        Some((inputs, base))
    }

    /// Uniforms de una capa para un plano de destino de `target` px.
    fn uniforms_for(&self, layer: &Layer, mut u: Uniforms, plane: Plane, target: (u32, u32)) -> Uniforms {
        let (cw, ch) = (self.canvas.0 as f32, self.canvas.1 as f32);
        let (sx, sy) = (target.0 as f32 / cw, target.1 as f32 / ch);
        u.rect = [
            layer.x / cw * 2.0 - 1.0,
            1.0 - layer.y / ch * 2.0,
            (layer.x + layer.w) / cw * 2.0 - 1.0,
            1.0 - (layer.y + layer.h) / ch * 2.0,
        ];
        let (blur, shadow_opacity) = layer.fx.shadow.unwrap_or((0.0, 0.0));
        u.quad = [layer.w * sx, layer.h * sy, blur * sx, shadow_opacity];
        if let Some(shape) = layer.fx.shape {
            u.shape = [shape.w * sx, shape.h * sy, shape.radius * sx, shape.border * sx];
            u.border = [
                ((shape.border_rgb >> 16) & 255) as f32 / 255.0,
                ((shape.border_rgb >> 8) & 255) as f32 / 255.0,
                (shape.border_rgb & 255) as f32 / 255.0,
                1.0,
            ];
            u.fx[0] = i32::from(layer.fx.shadow.is_none());
        }
        u.fx[2] = i32::from(layer.fx.shadow.is_some());
        u.modes[2] = plane as i32;
        // Programa: BT.709 en rango de vídeo (lo que esperan los codificadores).
        u.modes[3] = if plane == Plane::Rgba { 0 } else { 3 };
        u
    }

    /// Sube un buffer a la GPU (una vez por buffer: el mismo frame en dos lienzos o ticks no se repite).
    fn upload(&mut self, frame: &PixelBuffer) -> Option<Vec<wgpu::TextureView>> {
        let renders = self.renders;
        if let Some(upload) = self.uploads.get_mut(&frame.id()) {
            upload.used = renders;
            return Some(upload.views.clone());
        }
        let gpu = self.gpu.clone();
        let (w, h) = (frame.width() as u32, frame.height() as u32);
        let formats: &[(wgpu::TextureFormat, u32, u32, u32)] = match frame.pixel_format() {
            format::BGRA => &[(wgpu::TextureFormat::Bgra8Unorm, w, h, 4)],
            format::GRAY8 => &[(wgpu::TextureFormat::R8Unorm, w, h, 1)],
            format::NV12_VIDEO | format::NV12_FULL => {
                &[(wgpu::TextureFormat::R8Unorm, w, h, 1), (wgpu::TextureFormat::Rg8Unorm, w.div_ceil(2), h.div_ceil(2), 2)]
            }
            _ => return None,
        };
        let lock = frame.lock_read()?;
        let mut textures = Vec::with_capacity(formats.len());
        for (index, &(format, pw, ph, bpp)) in formats.iter().enumerate() {
            let plane = lock.plane(index)?;
            let texture = self.textures.get(&gpu, (pw, ph), format, false);
            gpu.queue.write_texture(
                texture.as_image_copy(),
                plane.data,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(plane.stride as u32), rows_per_image: Some(ph) },
                wgpu::Extent3d { width: pw.min((plane.stride as u32) / bpp), height: ph, depth_or_array_layers: 1 },
            );
            textures.push(texture);
        }
        let views: Vec<wgpu::TextureView> = textures.iter().map(|t| t.create_view(&Default::default())).collect();
        self.uploads.insert(frame.id(), Uploaded { _buffer: frame.clone(), views: views.clone(), textures, used: renders });
        Some(views)
    }

    fn full_canvas_layer(&self, content: LayerContent, opacity: f32) -> Layer {
        Layer {
            content,
            x: 0.0,
            y: 0.0,
            w: self.canvas.0 as f32,
            h: self.canvas.1 as f32,
            opacity,
            region: FULL_REGION,
            fx: LayerFx::default(),
        }
    }

    /// Capa que cubre todo el lienzo con `frame` (un render anterior).
    pub fn full_layer(&self, frame: PixelBuffer, opacity: f32) -> Layer {
        self.full_canvas_layer(LayerContent::Frame(frame), opacity)
    }

    pub fn render_preview_from_output(&mut self, output: &PixelBuffer, pw: u32, ph: u32) -> Option<PixelBuffer> {
        let layer = self.full_layer(output.clone(), 1.0);
        self.render(&[layer], Target::Preview(pw, ph))
    }

    pub fn set_twitch_alert(&mut self, _alert: Option<Arc<TwitchAlert>>) {}

    pub fn take_twitch_layers(&mut self) -> Option<TwitchLayers> {
        None
    }

    pub fn shows_twitch_alert(&self) -> bool {
        false
    }
}

fn even_size(w: u32, h: u32) -> (u32, u32) {
    (w.max(16) & !1, h.max(16) & !1)
}

fn set_nv12(u: &mut Uniforms, bt601: bool, video_range: bool) {
    u.modes[0] = 2;
    u.modes[1] = i32::from(!bt601);
    if video_range {
        u.decode[0] = 16.0 / 255.0;
        u.decode[1] = 255.0 / 219.0;
        u.decode[2] = 255.0 / 224.0;
    }
}

#[cfg(test)]
impl Compositor {
    fn renderer_name(&self) -> &str {
        &self.gpu.name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Effects, Source};

    fn solid_nv12(w: u32, h: u32, y: u8, cb: u8, cr: u8) -> PixelBuffer {
        let mut out = BufferPool::new(w, h, format::NV12_VIDEO, ColorMatrix::Bt709).unwrap().next_mut().unwrap();
        {
            let mut lock = out.lock().unwrap();
            lock.plane_mut(0).unwrap().data.fill(y);
            for pair in lock.plane_mut(1).unwrap().data.as_chunks_mut::<2>().0 {
                pair.copy_from_slice(&[cb, cr]);
            }
        }
        out.into_shared()
    }

    fn source(kind: SourceKind, rect: (f32, f32, f32, f32)) -> Source {
        Source {
            id: 1,
            name: "prueba".into(),
            kind,
            visible: true,
            locked: false,
            x: rect.0,
            y: rect.1,
            w: rect.2,
            h: rect.3,
            opacity: 1.0,
            crop: Default::default(),
            vertical: None,
            effects: Effects::default(),
        }
    }

    fn pixel(frame: &PixelBuffer, plane: usize, x: usize, y: usize) -> Vec<u8> {
        let lock = frame.lock_read().unwrap();
        let p = lock.plane(plane).unwrap();
        let bpp = if frame.pixel_format() == format::BGRA { 4 } else if plane == 0 { 1 } else { 2 };
        p.data[y * p.stride + x * bpp..y * p.stride + (x + 1) * bpp].to_vec()
    }

    /// Una cámara roja en la mitad izquierda de un lienzo negro: el programa
    /// sale en NV12 y el preview en BGRA, cada uno con su color.
    #[test]
    #[ignore = "necesita una GPU"]
    fn composes_a_camera_on_the_gpu() {
        let resources = MetalResources::prepare().expect("sin GPU");
        let mut compositor = Compositor::new(resources);
        compositor.set_canvas(1280, 720);
        // Rojo en BT.709, rango de vídeo: Y=63, Cb=102, Cr=240.
        let camera = solid_nv12(640, 360, 63, 102, 240);
        let mut scene = Scene { id: 1, name: "s".into(), sources: Vec::new() };
        scene.sources.push(source(SourceKind::Camera { device_id: String::new() }, (0.0, 0.0, 640.0, 720.0)));
        let layers = compositor.compose_at(&scene, 0, |_| Some(SourceFrame { frame: camera.clone(), person: None }));
        assert_eq!(layers.len(), 1);
        let started = std::time::Instant::now();
        let (program, preview) = compositor.render_frame(&layers, Target::Program, Some((640, 360))).expect("render");
        println!("render 720p + preview: {:?} en {}", started.elapsed(), compositor.renderer_name());
        assert_eq!((program.width(), program.height(), program.pixel_format()), (1280, 720, format::NV12_VIDEO));
        let red = pixel(&program, 0, 320, 360)[0];
        let black = pixel(&program, 0, 960, 360)[0];
        assert!((red as i32 - 63).abs() <= 2, "Y rojo: {red}");
        assert!((black as i32 - 16).abs() <= 1, "Y negro: {black}");
        let chroma = pixel(&program, 1, 160, 180);
        assert!((chroma[0] as i32 - 102).abs() <= 2 && (chroma[1] as i32 - 240).abs() <= 2, "CbCr rojo: {chroma:?}");
        let preview = preview.expect("preview");
        assert_eq!((preview.width(), preview.height(), preview.pixel_format()), (640, 360, format::BGRA));
        let bgra = pixel(&preview, 0, 160, 180);
        assert!(bgra[2] > 230 && bgra[1] < 20 && bgra[0] < 20, "preview rojo: {bgra:?}");
        assert_eq!(&pixel(&preview, 0, 480, 180)[..3], &[0, 0, 0]);

        // Fundido al 50 % entre la escena y negro: Y a medio camino.
        let (mixed, _) = compositor.render_transition(&layers, Some(&[]), 0.5, Target::Program, None).expect("fundido");
        let y = pixel(&mixed, 0, 320, 360)[0];
        assert!((y as i32 - (63 + 16) / 2).abs() <= 3, "Y del fundido: {y}");

        // Máscara circular: las esquinas del rectángulo quedan negras.
        scene.sources[0].effects.mask = Mask::Circle;
        let layers = compositor.compose_at(&scene, 0, |_| Some(SourceFrame { frame: camera.clone(), person: None }));
        let program = compositor.render(&layers, Target::Program).unwrap();
        assert!((pixel(&program, 0, 4, 4)[0] as i32 - 16).abs() <= 1);
        assert!((pixel(&program, 0, 320, 360)[0] as i32 - 63).abs() <= 2);
    }
}
