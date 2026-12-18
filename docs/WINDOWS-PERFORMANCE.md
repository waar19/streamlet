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

## Control dinámico de una conexión variable

El transporte actual es RTMP sobre TCP. En Windows `limit_unsent()` y
`queued_bytes()` en `crates/platform/src/linux/net.rs` no aportan la cantidad
pendiente en el socket; `src/engine/rtmp.rs` activa `TCP_NODELAY` y mantiene el
socket bloqueante con plazo. El Governor ve la cola de aplicación por destino
y bytes que terminaron de escribirse, pero no sabe directamente cuántos bytes
aceptó Winsock y aún no entregó la red. Es una **laguna de observación**, no
una demostración de que el búfer de Windows causó los recortes observados.
`Governor::step` cambia el objetivo de kbps; no cambia resolución ni fps en
el directo. Si el enlace cae muy por debajo del presupuesto de 1080p60, seguir
con ese tamaño a unos cientos de kbps degrada la imagen aunque no se pierdan
paquetes. Una escalera dinámica de resolución/fps es candidata, pero antes hay
que verificar que Twitch/Kick y el contenedor RTMP acepten el cambio de
secuencia y el nuevo fotograma clave sin cortar la sesión.

Literatura relevante y límites de aplicación:

- [Goel, Krasic y Walpole, *Low-Latency Adaptive Streaming over TCP*](https://www.eecg.utoronto.ca/~ashvin/publications/low-latency-tomccap08.pdf):
  un búfer TCP grande puede retrasar la señal de congestión que ve la app;
  proponen ajustar el búfer de envío. El trabajo es de 2008: medir en Winsock
  actual antes de fijar `SO_SNDBUF`. Microsoft distingue ese búfer de la
  ventana TCP y ofrece [SIO_TCP_INFO](https://learn.microsoft.com/en-us/windows/win32/api/mstcpip/ns-mstcpip-tcp_info_v1)
  para observar RTT, ventana, bytes en vuelo y retransmisiones.
- [Salsify, NSDI 2018](https://www.usenix.org/conference/nsdi18/presentation/fouladi)
  coordina códec y transporte por cuadro. La idea de evitar ráfagas y controlar
  el tiempo de envío es útil; su códec funcional y protocolo no equivalen a
  NVENC + RTMP/TCP.
- [Vidaptive, 2023](https://arxiv.org/abs/2309.16869) adapta el objetivo del
  codificador a un control de congestión sensible al retardo. Se evaluó sobre
  WebRTC; no se pueden copiar sus porcentajes de mejora a TCP/Starlink.
- [BBR, ACM Queue 2016](https://web.stanford.edu/class/cs244/papers/bbr.pdf)
  modela ancho de banda y RTT, pero explora capacidad enviando más.
  Las pruebas de Streamlet no demostraron que BBR2 gane a CUBIC en Windows;
  cambiar el algoritmo globalmente no es la siguiente corrección.

Siguiente experimento de red: en un receptor RTMP controlado, alternar varias
veces capacidad y RTT (por ejemplo 6→2→6 Mbps), con la misma escena/códec y
sin juego. Guardar, a la hora de **cada** decisión del Governor, ocupación y
edad de la cola por destino, bytes aceptados, duración de escritura, bitrate
pedido, cuadros descartados y TCP_INFO. Repetir en dos variantes: control
actual y control candidato. Comparar segundos bajo el objetivo visual,
descartes, latencia de cola, oscilaciones de bitrate y tiempo de recuperación.
Después repetir en Twitch privado, con IP remota anotada y orden alternado.
No usar sólo el promedio de kbps: puede subir mientras el espectador recibe
cuadros demasiado tarde.

### Primera medición local (16-12-2026)

Se añadió `scripts/bench-windows-network.ps1` y un proxy RTMP local en
`scripts/bench-windows-proxy.rs`. En cuatro pasadas consecutivas de 100 s,
con el mismo exe, vídeo de relleno, NVENC, 1280×720 a 30 fps y objetivo de
2800 kbps, el proxy limitó el envío a 6 Mbps durante 30 s, 2 Mbps durante
30 s y 6 Mbps el resto. Orden: fijo, dinámico, dinámico, fijo. El receptor
fue ffmpeg dentro de WSL; no se usaron Twitch, Kick ni una clave real.

| Modo | Máxima cola de aplicación | Desbordamientos | Bytes recibidos | Vuelta p95 |
| --- | ---: | ---: | ---: | ---: |
| Fijo 1 | 98,8 % | 4 | 33,9 MB | 4,32 ms |
| Dinámico 1 | 26,9 % | 0 | 28,5 MB | 4,84 ms |
| Dinámico 2 | 25,9 % | 0 | 28,9 MB | 4,92 ms |
| Fijo 2 | 96,2 % | 5 | 34,5 MB | 5,05 ms |

En las dos pasadas dinámicas, al entrar en el tramo de 2 Mbps el Governor
bajó de 2800 a 1564/1671 kbps. Con la cola despejada volvió a subir hasta
2322/2375 kbps **antes de terminar ese tramo**, y tuvo que recortar otra vez.
Tras recuperar el límite de 6 Mbps, acabó a 2089/2137 kbps: permaneció por
debajo del objetivo durante el resto de estas pasadas. Esto demuestra una
oscilación y una recuperación conservadora en **este perfil controlado**;
no cuantifica la calidad visual percibida en Twitch. La etapa de codificación
se mantuvo cerca de 30 fps y la vuelta p95 fue inferior a 5,1 ms en las cuatro
pasadas, de modo que estas colas no requieren un atraso sostenido del códec.

Las trazas de estas pasadas están en `target/bench-windows-network/` (no se
versionan). `MIDULIVE_TCP_TRACE=1` registra el destino IP, la cola por destino
y la duración de `flush_pending`; en producción normal no activa estas trazas.
El proxy es un techo de lectura en loopback: su RTT fue 0 ms y no modela
pérdidas, variación de Starlink, TCP hacia una ingesta real ni el coste del
juego/captura D3D11. La comparación muestra una ventaja del control dinámico
para evitar desbordamientos **y** una oportunidad para mejorar la recuperación;
no prueba que ese ajuste mejore un directo real. El siguiente control debe
añadir RTT/variación y luego comparar una emisión privada con la misma IP,
escena y códec antes de cambiar el Governor.

Referencias: [Windows Graphics Capture](https://learn.microsoft.com/en-us/windows/uwp/audio-video-camera/screen-capture),
[GStreamer d3d11screencapturesrc](https://gstreamer.freedesktop.org/documentation/d3d11/d3d11screencapturesrc.html),
[GStreamer nvd3d11h264enc](https://gstreamer.freedesktop.org/documentation/nvcodec/nvd3d11h264enc.html),
[guía NVENC](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.0/nvenc-video-encoder-api-prog-guide/),
[períodos de audio WASAPI](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/low-latency-audio).
