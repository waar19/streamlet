# Rendimiento de vídeo, audio y red en Windows

Estado: investigación del 15-12-2026. Las medidas siguientes se hicieron con
Streamlet en el mismo portátil (Radeon 780M + RTX 4060). No demuestran que una
ruta de GPU sea la causa de las bajadas de bitrate.

## Ruta actual, comprobada en el código

1. `crates/platform/src/windows/screencast.rs`: Windows Graphics Capture
   entrega cuadros D3D11; `d3d11download` los pasa a memoria del sistema.
2. `src/engine/linux/compositor.rs`: wgpu compone en la GPU principal, copia
   los planos del resultado a buffers legibles por CPU (`copy_texture_to_buffer`)
   y espera `map_async`. La vista previa puede añadir otra lectura.
3. `crates/platform/src/linux/video_encode.rs`: GStreamer recibe planos en
   memoria del sistema y codifica con NVENC, AMF, Media Foundation o x264.
   Usar NVENC no implica que el cuadro haya permanecido en la GPU.

El registro del equipo del 15-12 muestra **AMD Radeon 780M (Vulkan)** para el
compositor y `nvh264enc` en la RTX. El prototipo D3D11 no puede sustituir sólo
al codificador: también debe resolver la interoperabilidad D3D11↔Vulkan y
AMD↔NVIDIA, o medir una ruta completa alternativa sobre D3D11.

Como orden de magnitud, un BGRA de 1920×1080 ocupa 8,3 MB; a 60 imágenes/s
serían 498 MB/s para **esa** descarga si la fuente realmente entrega 60.
Un resultado NV12 de ese tamaño ocupa unos 3,1 MB; a 60/s, 187 MB/s de lectura
de planos, sin contar alineación, vista previa ni movimientos entre adaptadores.
Son tamaños calculados, no ancho de banda ni coste medidos en este equipo.
4. `src/engine/output.rs` y `src/engine/rtmp.rs`: cada destino tiene cola de
   paquetes y conexión de salida. La escritura puede bloquearse; el contador
   de bytes de vídeo avanza al completarse el lote. El Governor consulta la
   cola y ese contador, no los tiempos de GPU.
5. `crates/platform/src/linux/audio_capture.rs` captura WASAPI a 48 kHz
   estéreo; `src/engine/audio.rs` mezcla con 50 ms de espera por entrada;
   `crates/platform/src/linux/aac.rs` codifica AAC. El modo WASAPI de período
   mínimo se quitó porque producía chasquidos en el audio local.

## Observaciones que separan etapas

- Banco local nuevo, 30 s por calidad, mismo vídeo de movimiento, HEVC/NVENC,
  sin red ni captura WGC, descartando los 5 s iniciales: a 720p30/2800,
  vuelta p95 2,52 ms, p99 3,29 ms, CPU media 9,2 %, 0 cuadros tarde;
  a 1080p60/6000, vuelta p95 2,19 ms, p99 2,34 ms, CPU media 17,9 %,
  0 cuadros tarde. El p50 de 1080p60 fue 0,13 ms: algunos ciclos parecen
  reutilizar el cuadro anterior, pero este banco no contó imágenes distintas
  de la fuente. Esta pareja
  **no** compara el coste de WGC ni demuestra que 1080p60 sea igual de barato.
- Con Fortnite activo, una emisión privada de 60 s a Twitch a 1080p60/6000
  produjo 3618 cuadros codificados, 1 retrasado y 136 descartados por red.
  La captura de ventana avanzó cerca de 300 cuadros por cada 10 s. Por tanto,
  60 cuadros codificados/s **no** prueban 60 imágenes diferentes/s de esa
  fuente: el compositor puede reutilizar la última captura.
- Otra emisión privada de 60 s a 720p30/2800 produjo 1815 cuadros
  codificados, 2 retrasados y 0 descartados por red. Hubo un recorte temporal
  de bitrate de 2800 a 1510 kbps. Un solo par no mide confiabilidad futura.
- A 1080p60/6000 hacia un receptor RTMP local hubo 1809 cuadros codificados,
  21 retrasados y 0 descartados por red. Las capturas y el codificador siguieron
  avanzando. Las muestras de vídeo grabado cambiaron cada segundo.
- El último registro de una emisión real a 1080p muestra recortes mientras la
  cola de salida subía del 16 % al 50 %. Esto apunta a presión en la salida;
  no identifica por sí solo si la causa está en Windows TCP, Starlink, la ruta
  de ingesta o el envío de Streamlet.
- El asistente mide la subida con Cloudflare y sondea la latencia de un destino.
  Eso no mide el caudal sostenido **hacia Twitch y Kick simultáneamente**. Una
  recomendación de 1080p60 basada en esa prueba es provisional, especialmente
  en una línea de capacidad variable como Starlink.

Estas observaciones descartan que una captura permanentemente congelada sea
necesaria para los descartes de red de esos ensayos. **No** descartan que las
copias consuman CPU/GPU, reduzcan FPS del juego o causen retrasos ocasionales.

## Experimento mínimo antes de cambiar la ruta de GPU

`--selftest --perf` ya acumula p50/p95/p99 del ciclo de composición y p95 del
programa (`src/engine/perf.rs`), sin escribir un log por imagen. Usarlo como
línea de base. Para localizar el coste de una copia concreta aún faltan
histogramas por etapa y contadores acumulados por cada 10 s, fuera del hilo
de audio y sin registrar claves:

- Captura: generación y edad del último cuadro de cada fuente, resolución y
  duración de descarga D3D11.
- Compositor: tiempo de CPU, espera de GPU/readback, cuadros producidos y
  retrasados, y tamaño de cada plano copiado.
- Codificador: tiempo entre entrega y paquete de salida, cola, cuadros
  descartados, backend y GPU utilizada.
- Audio: bloques tardíos o incompletos por entrada, llenado del mezclador,
  retraso y reinicios de WASAPI.
- Red: cola por destino, bytes escritos, duración de cada escritura, bitrate
  solicitado y descartes. Si se usa TCP_INFO, registrar la IP remota y no
  llamar «bytes confirmados» a los bytes escritos.

Hacer primero dos pasadas de 3 a 5 minutos a un RTMP **local**, con la misma
escena y calidad, una con vídeo de relleno y otra con juego/captura. Después,
con permiso explícito, repetir como emisión privada al mismo destino e IP.
La comparación local separa la carga del equipo de la ruta a Twitch; repetir
en orden alternado reduce el sesgo por cambios de Starlink. No comparar dos
versiones con escenas, encoders o bitrates distintos.

## Decisión de arquitectura

GStreamer ofrece `nvd3d11h264enc`, que acepta `D3D11Memory`, y Windows
Graphics Capture entrega superficies Direct3D. Esto permite construir un
prototipo que mantenga el cuadro en GPU. En este portátil el compositor usa
la Radeon principal y NVENC usa la RTX: compartir recursos entre adaptadores
puede añadir otra copia o sincronización. Medir ambas GPUs antes de cambiar
la ruta de producción. Una versión directa debe conservar la vista previa,
los dos lienzos, escalado, recortes y recuperación del dispositivo.

Sólo adoptar el prototipo si reduce p95/p99 de tiempo por cuadro, carga del
juego o cuadros retrasados en pasadas comparables, sin empeorar estabilidad,
audio o codificación. No esperar que una ruta sin copia arregle una cola RTMP
que crece mientras captura y codificación cumplen el ritmo.

Referencias: [Windows Graphics Capture](https://learn.microsoft.com/en-us/windows/uwp/audio-video-camera/screen-capture),
[GStreamer d3d11screencapturesrc](https://gstreamer.freedesktop.org/documentation/d3d11/d3d11screencapturesrc.html),
[GStreamer nvd3d11h264enc](https://gstreamer.freedesktop.org/documentation/nvcodec/nvd3d11h264enc.html),
[guía NVENC](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.0/nvenc-video-encoder-api-prog-guide/),
[períodos de audio WASAPI](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/low-latency-audio).
