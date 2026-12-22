# Pendientes de Streamlet

Estado al 22 de diciembre de 2026. La última versión publicada es la 0.9.2
(20-12-2026), para Windows y Ubuntu. Las rondas 0.6.0 y 0.7.0 de más abajo se
conservan como historial de pruebas y medidas.

Las medidas de captura, composición, codificación, audio y RTMP en Windows
están en [WINDOWS-PERFORMANCE.md](WINDOWS-PERFORMANCE.md).

## 0. Lo primero

- [ ] **FPS por debajo de 60 en directo.** En los dos directos con la 0.9.2 a
  720p60, NVENC recibió 52,8 y 35,4 FPS de media (tabla siguiente). WGC
  entregó la misma media en ambos y no hubo descartes de cola: las imágenes ya
  faltaban al llegar de la captura. Falta saber si
  el juego dibujaba menos o si las perdía la captura: repetir anotando los FPS
  del juego.
- [ ] **CI de Windows.** Falla desde la 0.8.9 antes de compilar porque
  gstreamer.freedesktop.org no responde, así que GitHub no ha comprobado ni la
  0.8.9 ni la 0.9.2. El arreglo (`scripts/ci-gstreamer.ps1`, con reintentos y
  caché) está en la rama `ci/gstreamer-cache`. Falta integrarlo y verlo pasar
  cuando vuelva el sitio.
- [ ] **Pruebas que fallan en Windows.** Con la 0.9.2 pasaron 653 de la
  aplicación y 54 de la plataforma. Estas cuatro fallan desde la 0.9.0 por lo
  menos, y la CI no las ve porque sólo pasa las de `midulive-platform`:
  - `config::canvas_tests::browser_urls_are_normalized`
  - `engine::browser::tests::an_animated_page_reaches_the_source_fps`
  - `engine::compositor::cards::tests::weights_snap_like_css`
  - `ui::ui_tests::a_window_source_can_pick_another_window`

  `engine::browser::tests::a_page_that_moves_to_another_site_keeps_drawing`
  falló una vez y pasó al repetir las del navegador en serie.
- [ ] **Temperatura.** Sostener menos de 85 °C en la RTX al grabar o emitir. El
  19-12, grabando Fortnite, promedió 88,13 °C (86,67 °C con el juego a 60 FPS).
  En los directos con la 0.9.2 llegó a 89 y 87 °C.

### Directos reales en Windows, 20 y 21 de diciembre

Sacado del registro de la app. El bitrate medio es el objetivo pedido al
codificador, ponderado por tiempo. No mide lo que vio el espectador.

| Versión | Destinos | Inicio | Duración | Medio / mínimo (kbps) | Bajadas | Por debajo de 1500 kbps | FPS de NVENC |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| 0.8.9 | Twitch y Kick | 480p30 a 1100 | 5 h 49 min | 1095 / 300 | 10 | todo (inicio a 1100) | 30,0 |
| 0.9.0 | Twitch | 720p30 a 1900 | 37 min | 1631 / 475 | 57 | 23 % | 30,0 |
| 0.9.1 | Twitch | 480p30 a 1500 | 10 min | 1487 / 843 | 2 | 3 % | 29,4 |
| 0.9.2 | Twitch | 720p60 a 3800 | 24 min | 2384 / 335 | 86 | 18 % | 52,8 |
| 0.9.2 | Twitch | 720p60 a 4500 | 19 min | 3780 / 1192 | 26 | 4 % | 35,4 |

La conexión y el juego cambiaron entre directos: la tabla no permite atribuir
las diferencias a la versión. No incluye los arranques de menos de dos minutos.

- [ ] En el banco local, la 0.9.1 y la 0.9.2 vuelven a 4500 kbps en 27–30 s y la
  0.9.0 en 102 s. En directo, los recortes seguidos continúan (86 bajadas en 24
  minutos). Comparar versiones en la misma conexión, alternando el orden.
- [ ] La ruta directa D3D11 pasó al respaldo por RAM el 20-12 en un directo con la
  0.8.8 y en otro con la 0.9.1. Buscar la causa.
- [ ] Repetir Twitch y Kick a la vez con la 0.9.x: sólo se ha hecho hasta la 0.8.9.

### Otras comprobaciones en Windows

- Conservar el intervalo de WGC en 0 ms: con 4 y 8 ms aumentó la variación entre
  entregas.
- [ ] Comparar GPU y RAM con `--scaled-480p`, comprobar el relevo con
  `--ram-fallback` y repetir en 1080p60.
- [ ] Validar las categorías de Twitch en la nueva portátil sin abrir dos copias
  con la misma sesión.

## 1. Cuentas sin crear apps (lo hace quien publica Streamlet)

Objetivo: quien instale Streamlet sólo pulsa «Conectar». Diseño en
`docs/superpowers/specs/2026-12-12-conectar-cuentas-sin-apps-design.md`.

### Kick
- [x] Servidor de canje desplegado en `https://streamlet-kick.brk718.com/token`
  (Cloudflare Worker `streamlet-kick-token`, cuenta brk718, código en
  `server/kick-token/`). Ya tiene los secretos: el 22-12-2026
  dejó de responder 503 «server not configured».
- [x] Crear la app «Streamlet» en kick.com → Ajustes → Desarrollador:
  - Dirección de vuelta: `http://localhost:51847/callback`
  - Permisos: `user:read channel:read channel:write chat:write`
- [x] Poner sus secretos en el servidor (cada comando pide el valor; se
  escribe en la terminal, nunca en el chat ni en un archivo del repo):
  ```bash
  cd server/kick-token
  npx wrangler secret put KICK_CLIENT_ID
  npx wrangler secret put KICK_CLIENT_SECRET
  ```
- [x] Rellenar `MIDULIVE_KICK_CLIENT_ID` y la dirección del servidor en
  `.env.local`.
- [ ] Probar el inicio de sesión real: conectar, escribir en el chat,
  cambiar título y categoría, desconectar. No consta ninguna prueba. Emitir a
  Kick por RTMP y leer su chat sí funciona en directos reales.
- Para cambiar el secreto más adelante: se cambia en Kick y se repite
  `npx wrangler secret put KICK_CLIENT_SECRET`. No hace falta otra build.

### Twitch
- [x] Crear la app «Streamlet» en https://dev.twitch.tv/console/apps:
  tipo de cliente **Público**, categoría «Broadcasting Suite», dirección
  `http://localhost`.
- [x] Rellenar `MIDULIVE_TWITCH_CLIENT_ID` en `.env.local`.
- [ ] Probar seguidores en directo (alerta «¡Nuevo seguidor!»): hace falta
  volver a conectar Twitch para el permiso `moderator:read:followers`.

### YouTube (más largo; se puede dejar para después)
- [ ] Proyecto «Streamlet» en Google Cloud con YouTube Data API v3 y
  cliente OAuth «App de escritorio» → `MIDULIVE_YOUTUBE_CLIENT_ID` y
  `MIDULIVE_YOUTUBE_CLIENT_SECRET` en `.env.local`.
- [ ] Verificación de Google. Hasta entonces sale el aviso de «app no
  verificada» y sólo admite 100 usuarios en total. Pide política de
  privacidad, página de inicio en un dominio propio y un vídeo de demostración.
- Cuota del chat: pregunta cada 4–12 s a 5 unidades cada vez, y la
  cuota de 10 000 unidades al día es **compartida entre todos los usuarios**
  del proyecto: da para unas 2–6 horas de directo en total.
  `liveChatMessages.streamList` se descartó porque no ahorra (ronda 0.6.0).
- [ ] Cuando haya usuarios: pedir más cuota (auditoría de YouTube API).
- Mientras tanto YouTube funciona sin iniciar sesión, sólo con la clave fija.

### Si cambia `.env.local`
- `touch build.rs` y rehacer los paquetes como dice [PUBLICAR.md](PUBLICAR.md).

## 2. Instagram, TikTok, X y Facebook

La app ya emite a los cuatro por RTMP; falta la clave de cada cuenta y
**ninguno se ha probado en un directo real**.

- [ ] **Instagram:** cuenta profesional (creador o empresa). Clave en
  Live Producer (web), distinta en cada directo. La app ya la pide al emitir
  si la anterior se usó.
- [ ] **TikTok:** acceso a LIVE (las guías dicen 1000 seguidores y +18) y,
  aparte, acceso a la clave RTMP. Hay que pegar también el servidor. La app
  pide la clave nueva al emitir.
- [ ] **X:** Premium. Media Studio → Producer → Sources → RTMP (X puede
  estar moviéndolo a «Live Studio»).
- [ ] **Facebook:** Live Producer → marcar «clave de transmisión
  persistente» y pegarla una vez.
- [ ] **fps del lienzo vertical:** usa los fps del principal (a 60 fps,
  Instagram y TikTok reciben 60). No se encontró qué exige Instagram; una
  guía de terceros habla de 720×1280. Confirmarlo en la primera prueba real
  y, si lo rechaza, limitar el vertical a 30 fps.
- Chat, título y alertas en estas cuatro: Instagram, TikTok y X no tienen
  API pública para eso. Facebook sí (Live Video API), pero exige revisión de
  Meta: para más adelante.

## 3. Pruebas a mano en la app instalada

- [ ] Asistente de configuración (Ajustes → Asistente de configuración, o
  con una configuración nueva): aspecto, textos y «Aplicar». Sólo se ha
  visto en pruebas sin pantalla.
- [ ] Pedir la clave nueva de Instagram/TikTok al emitir.
- [ ] Indicación de «mantener para parar» («Al parar, terminarás en N
  destinos»).
- [ ] Fuente web con una alerta real (StreamElements, Streamlabs): que se
  vea transparente, que suene y que «Recargar» funcione. Sólo se ha probado
  con páginas locales y Chrome sin ventana.
- [ ] Quitar el fondo con la cámara de verdad: bordes, pelo, manos y con
  poca luz. Sólo se ha probado con una persona dibujada.

## 4. Rendimiento y Windows

- Coste por repintado medido en Linux (release): frame del preview 0,28 ms,
  vúmetros 0,26 ms, tick de 1 s en directo 1,2 ms, repintado completo
  2,2 ms (≈1 vez por segundo). Sin cuellos de botella en la interfaz.
- Windows: en uso en un equipo real, con captura de ventana, NVENC y directos a
  Twitch y Kick (sección 0). Sólo se ha medido en un portátil con Radeon 780M y
  RTX 4060. Falta probarlo en equipos con sólo AMD o Intel.
- Linux: falta medir el motor con captura de pantalla real (el selftest
  pide permiso al portal), en una sesión preparada para ello.

### Ronda de rendimiento (equipos y conexiones modestos), hecho
- Imágenes: memoria reutilizada (sin reservar cada frame); pantallas BGRx
  sin pasar por `videoconvert`; preview a 30 fps en directo con el modo
  ahorro.
- x264: preset según megapíxeles por hilo (en directo nunca más lento que
  `veryfast`); sin GPU, la grabación usa el vídeo del directo; Enhanced
  Broadcasting sin codificador por hardware emite de la forma normal; a
  Twitch se le dice la GPU y los núcleos reales.
- Red: `TCP_NOTSENT_LOWAT` (256 KB) en Linux; un parón de hasta 20 s no
  corta la conexión; el bitrate dinámico recuerda el nivel que falló (sube
  al 90 %, espera un minuto, y dobla la espera si vuelve a fallar); AMF y
  Quick Sync bajan también su máximo.
- Avisos: se cuentan las imágenes que el codificador pierde y, si en 10 s
  se pierde más del 2 %, se dice si es la composición (GPU ocupada), el
  codificador (GPU o procesador) o la conexión.

### Rendimiento, siguiente fase
- ~~Asistente: cable / wifi / datos / satélite y prueba de estabilidad de
  40 s con predicciones~~ y ~~modo «equipo modesto»~~: hecho. Falta:
  - El retardo se mide abriendo conexiones TCP (no ICMP): un servidor que
    tarde en aceptar cuenta como latencia. Suficiente para comparar con y
    sin carga.
  - macOS: no detecta cable / wifi ni batería (sale «No se sabe»).
  - Probar en Windows real la detección (GetBestInterface + GetIfEntry2 y
    GetSystemPowerStatus). No consta esa comprobación.
- La cámara se elige por la altura del lienzo y se decodifica MJPEG en la
  CPU; el compositor espera a la GPU (`poll(Wait)`) en cada frame.
- ~~La captura de pantalla no se pausa cuando su fuente no se ve~~: hecho
  (1 imagen por segundo mientras su escena no sale). Falta medirlo con una
  captura real (pide permiso al portal).
- Windows: no se limita el búfer de envío (se ajusta solo al retardo). Ya se ha
  usado en directos con un juego abierto.

### Pruebas
- Una prueba de interfaz que abre la ventana principal y termina enseguida,
  ejecutada sola, a veces falla o se cuelga al cerrar el proceso (≈1 de cada
  10; con el motor aún arrancando). Con la suite completa no pasa.

## 5. Publicar

- [x] 0.9.2 publicada el 20-12-2026: instalador y ZIP de Windows y `.deb`.
- No publicar ni subir etiquetas hasta dar el OK. Los pasos están en
  [PUBLICAR.md](PUBLICAR.md).
- [ ] `C:\src\streamlet-gstreamer` no está en el equipo donde se revisó esto el
  22-12-2026. PUBLICAR.md la usa para compilar: recuperarla o rehacerla antes
  de la próxima versión.
- [ ] El instalador de Windows se distribuye sin firma Authenticode.
- `prueba.flv` no va al repo.

## 6. Detalles menores apuntados (no bloquean)

Ya arreglados (12/12): clips que se cortaban al cerrar la app, clips sin
tope de memoria, aviso de espacio para clips, clip mudo sin aviso, EventSub
que reintentaba con la sesión caducada, ttl de Kick sin acotar, revocar
también el token de renovación de Kick y el doble envío de «Actualizar».

Ya arreglados (12/12, ronda de ajustes): avisos al caerse o volver un
destino y «Reintentar»; clave rechazada que dejaba de reintentar sin
avisar; grabación HEVC que pasa a H.264 si no hay HEVC; URL de servidor
no válida (no para los demás destinos); edición bloqueada de un destino en
directo; confirmación de Ctrl+Mayús+S en directo; ajustes ilegibles que se
recuperan por partes; aviso si no se pueden guardar; menciones de
moderador con tu usuario; borrar escenas en directo pide confirmación; cola
del codificador que ya no se atasca (y vuelve a x264 tras tres fallos de la
GPU); audio del sistema que se reabre; tope de memoria de la grabación;
textos de Windows; validación de bitrate y carpeta; errores de YouTube
visibles; atajo del micrófono y retraso del micrófono.

### Ronda 0.6.0 (hecho, sin probar a mano en la app instalada)
- Grabación en MKV (Ajustes → Grabación → Formato), comprobada con
  `ffprobe` y decodificando con `ffmpeg` sin errores. Los clips siguen en MP4.
- Atajos editables (Ajustes → General → Atajos de teclado) y atajos con la
  app en segundo plano: portal GlobalShortcuts en Linux, `RegisterHotKey` en
  Windows. **Sin probar en un escritorio real**: el portal abre un diálogo
  la primera vez (GNOME 48+ o KDE; en otros escritorios dirá que no lo
  ofrece). En macOS no hay atajos globales todavía.
- Modo estudio: botón de dos columnas en el panel de escenas, «Pasar a
  directo» (atajo Ctrl+Mayús+T) y marca «PROGRAMA». La vista previa (que se
  edita) a la izquierda y el programa, más pequeño, a la derecha, con su
  rótulo; en los dos lienzos. No se ha mirado en la app instalada.
- Rendimiento medido (Linux, release de pruebas): componer 1080p con un
  vídeo y 7 fuentes, 2,4 ms de mediana (4,6 ms máx.) de 33 ms; decodificar
  MJPEG 1080p de la cámara, ~2 ms por imagen. No compensa solapar la GPU
  con la siguiente imagen ni tocar la cámara. En Windows no se fija el
  búfer de envío: se ajusta solo al retardo y fijarlo limitaría la subida.
- Chat de YouTube: `liveChatMessages.streamList` cuesta lo mismo (5
  unidades) y el servidor corta cada ~10 s, así que no ahorra cuota frente
  al sondeo adaptativo actual (4–12 s). Se queda el sondeo.
- Con Ajustes abierto, los atajos de la ventana principal no responden (ya
  era así).

### Ronda 0.7.0 (hecho, sin probar a mano en la app instalada)
- **Páginas web como fuente** (Linux y Windows): Chrome, Chromium, Brave o
  Edge del equipo sin ventana (`--headless=new`), por el protocolo DevTools.
  Un solo proceso para todas las fuentes, con una ventana por fuente;
  imágenes PNG con `Page.startScreencast`. Fondo transparente, CSS propio,
  tamaño, fps y «Recargar». Se para cuando nadie mira. Si la app muere, el
  navegador muere con ella (Linux: `PR_SET_PDEATHSIG` desde un hilo que vive
  siempre, porque la señal va ligada al hilo que lanza el proceso; Windows:
  Job Object). Variable `MIDULIVE_BROWSER` para elegir otro navegador.
  - Medido a 1080p (release de pruebas): alerta animada a 30 fps, la app
    3,5 ms por imagen y Chrome ~90 % de un núcleo; cambiando toda la página
    en cada imagen, ~17 fps (límite de Chrome); página quieta, 0.
    `--disable-gpu` no cambia nada y `Page.captureScreenshot` no es más
    rápido.
  - Arreglado de camino: quitar la primera fuente web cerraba el navegador
    de las demás; las páginas animadas iban a la mitad de los fps.
- **Quitar el fondo** (Linux y Windows): MediaPipe Selfie Segmentation
  (`resources/models/selfie_segmentation.onnx`, 462 KB, Apache-2.0, de
  onnx-community) con tract, sin librerías del sistema. Máscara de 256×256
  suavizada en el tiempo como en Mac. «Recorte rápido» ejecuta el modelo en
  uno de cada dos frames. Medido (Ryzen 7 7840HS, release de pruebas): 13,5
  ms por imagen 1080p (12,3 ms el modelo, en un hilo), un 40 % de un núcleo a
  30 fps. Si el modelo no da abasto, la cámara recortada baja de fps; con
  «Recorte rápido», mucho menos.
  - El paquete .deb pasa de 14,9 a 20,6 MB, casi todo por tract (lee el
    ONNX y optimiza el modelo al arrancar). Se podría convertir el modelo a
    NNEF al compilar y usar sólo `tract-nnef` si el tamaño importa.
- `THIRD_PARTY_LICENSES.md` regenerado con `scripts/licenses.sh`: el modelo
  (en `scripts/licenses.hbs`) y, por primera vez, las librerías de Linux y
  Windows. `about.toml` sólo miraba los destinos de macOS, así que faltaban
  wgpu, GStreamer, tract y las demás. Ahora salen 763 crates (antes 456),
  todos con licencias aceptadas.
- **Audio a gorgoteo (arreglado, Linux y Windows):** medido con un tono de
  1 kHz por el audio del sistema, una app suelta y una pestaña del
  navegador, contra un servidor RTMP local. Antes: 100 % de los tramos con
  distorsión (ruido a −4,6 dB del tono, saltos cada 1024 muestras). Causa:
  el mezclador leía cada bloque justo al acabar su tiempo, pero PipeWire
  entrega el audio en paquetes al terminarlos y unos ms tarde; el final de
  casi cada bloque salía en silencio y lo que llegaba después se tiraba.
  Ahora se mezcla con 50 ms de margen (`INPUT_LATENCY` en
  `src/engine/audio.rs`; 0 en macOS). Después: tono intacto en las tres
  vías (0 % de cortes y de distorsión, −56 a −60 dB). La prueba
  `packets_that_arrive_after_their_time_mix_without_gaps` lo fija; la
  autoprueba acepta `--app NOMBRE` para repetir la medición.
  - Queda medir el micrófono: en la autoprueba llegó en cero exacto a partir
    del segundo 7 (pendiente de ver si es la app o el sistema).
- **Calidad automática** (Ajustes → Salida → Red, activada por defecto; ahí
  se ve la subida guardada):
  con la subida conocida repartida entre todas las copias del directo (también
  las del lienzo vertical) y el máximo de cada plataforma, el lienzo principal
  sale con el escalón más alto del asistente que cabe (`auto_plan_for` en
  `src/setup/recommend.rs`), nunca por encima de lo elegido. Las escenas se
  siguen componiendo al tamaño del lienzo: el codificador escala (GStreamer
  `videoscale`) y se salta un fotograma de cada dos para 30 desde 60. La
  subida se aprende en directo (`src/engine/core/link.rs`: con todas las colas
  llenas, lo que sale es lo que da; sin cola un minuto, «al menos», que sólo
  corrige una cifra que se quedó corta) y la guarda también el asistente. Si a
  mitad de directo se ve que no da, el chat lo dice una vez.
  - Falta: cambiar de calidad en pleno directo sin cortar. Se descartó
    reconectar solo (Kick/IVS no deja dos conexiones a la vez y YouTube puede
    cerrar la emisión al cortarse) y cambiar de resolución en la misma
    conexión (Twitch e IVS lo desaconsejan).
  - Medición en directo (13-12-2026, Kick por cable): Cloudflare daba 6–19
    Mbps de subida, pero a Kick (RTT ~110 ms, pérdidas, cubic) sólo pasaban
    1,5–3 Mbps y el bitrate dinámico subía y caía a 1400 sin parar. El
    medidor tomaba el percentil 75 de las muestras con cola llena y guardó
    5245 kbps (las ráfagas de TCP entre pausas de recuperación). Ahora toma
    la media sin contar cortes de 1 s o más
    (`bursts_between_short_pauses_measure_the_average`). BBR
    (`net.ipv4.tcp_congestion_control=bbr`) aguanta mejor la latencia con
    pérdidas. Medido el mismo día: con cubic, 1,5–2 Mbps y caídas a 1400
    cada medio minuto; con BBR, 1080p60 a 5600 kbps estable (5,4–6,1 Mbps
    confirmados por Kick, ninguna caída en 8 min). Ajustes → Salida → Red lo
    sugiere en Linux si está instalado y no activo (`bbr_hint`). Windows no
    trae BBR y sigue con cubic. Al cortar, el registro dice cuánto se reenvió
    («Red de la emisión»).
  - **BBR2 en Windows, descartado (15-12-2026)**. Se puede elegir por socket
    antes de conectar (`TCP_CONGESTION_ALGORITHM` = 6, sin documentar).
    Directos de 2 min a Twitch en modo prueba, 720p30 a 2800 kbps, por
    Starlink (RTT ~100 ms), alternando: cubic 2409 kbps de media y ninguna
    imagen perdida; BBR2 1624 y pérdidas en 3 de 4, porque arranca muy
    despacio. Esa mañana, en WSL: BBR 2757 y cubic 2088; cubic en Windows,
    2231. La diferencia con Linux es el algoritmo, no el equipo ni el códec.
    Se mide con `--selftest --twitch-test --kbps N` (no sale en directo),
    `MIDULIVE_IP=4|6`, `MIDULIVE_TCP_TRACE=1` (Windows) y, en Linux,
    `MIDULIVE_TCP=cubic`.
  - **Por probar**: enviar desde Windows a través de WSL, que sí tiene BBR
    (sólo para equipos con WSL).
  - **La medida al bajar, corregida (15-12-2026)**: `video_bytes_sent` avanza
    por lotes y se miraba cada ~267 ms, así que se bajaba a cerca de la mitad
    de lo que daba la conexión (a 1256 cuando salían 2295). Ahora el
    gobernador mide los últimos 2 s (`MEASURE`). Con 2800 fijos
    (`--fixed-bitrate`) se perdieron imágenes en 3 de 4 pruebas de 150 s (243,
    106 y 92): bajar sí hace falta. Alternando 4 y 4 en Twitch, ninguna imagen
    perdida; los peores cortes pasan de ~50 % a ~82 % de lo que salía y el mínimo, de
    700 a 1058 kbps. La media sube de 2066 a 2206, pero la conexión varió
    tanto entre pruebas que esa diferencia no demuestra nada.
  - El registro dice el motivo de cada bajada («cola 18 %, salían 1861 kbps»).
    Con `MIDULIVE_TCP_TRACE=1` anota además la cola en cada muestra (`COLA
    ocupación desbordes bytes`).
  - **La espera antes de subir ya no se dobla (15-12-2026)**: eran 10, 20 y
    40 s, casi siempre con la cola vacía; ahora siempre 10. En la simulación,
    el tiempo por debajo de 1500 baja del 39 % al 18 %, con alguna bajada más.
  - **Paradas del PC**: si las muestras tardan más de 600 ms (`FREEZE`), la app
    ha estado parada y las imágenes atrasadas llenan la cola. Se tomaba por la
    conexión y se bajaba a 300 (también en la 0.8.4). Ahora, 2 s sin bajar
    salvo que se pierdan imágenes. Comprobado con los datos de la parada real;
    suspender el proceso a propósito no llenó la cola, así que falta verlo en
    otra parada de verdad.
  - Resultado, alternando con la 0.8.4 en Twitch (11 y 11 emisiones de 150 a
    180 s, añadiendo los cambios uno a uno): ninguna imagen perdida; por debajo
    de 1500 kbps, del 25 % al 15 % del tiempo; media de 2198 a 2280 kbps, una
    diferencia menor que la que hay entre dos emisiones iguales.
  - Primer directo real con la 0.8.5 (15-12-2026, 19 min a 2800 kbps): objetivo
    medio de 2691 kbps, 6 bajadas, mínimo 867, 36 s por debajo de 1500 y sin
    descartes. Desde el minuto 8 no bajó de 2800.
- **Cambio de escena con la ventana oculta (15-12-2026, en la 0.8.6)**.
  Sin emitir ni grabar y con el preview sin pintar 1,5 s, el compositor no
  dibuja, y tampoco terminaba las transiciones: las capturas de la escena
  anterior seguían abiertas hasta volver a ver la ventana. Ahora terminan. Se vio
  porque `captures_of_other_scenes_idle_until_shown` esperaba sin límite y se
  colgó una vez. En la app nada espera así: no se colgaba. Con 20 copias a la
  vez compitiendo por la GPU, la prueba antigua se cuelga 18 de 80 veces y la
  corregida, ninguna de 80.
- **Atascos cortos (13-12-2026, segundo directo a Kick)**: con la ruta peor
  (RTT 190 ms, ~1,6 % de bytes reenviados) hubo atascos de pocos segundos cada
  pocos minutos (5600 → 1050 kbps, ~60 imágenes perdidas) y la subida
  gradual tardaba ~40-60 s en volver. Ahora, si el bitrate llevaba ≥ 60 s sin
  cortes, con 10 s de calma vuelve de un salto al 90 % (`quick_return` en
  `Governor`); si falla otra vez al volver, sube poco a poco como antes.
  Falta verlo en un directo real.
- **Pruebas con canales de app**: al ejecutar sueltas algunas pruebas que
  añaden un canal de audio de app (`add_app_audio`, p. ej. `-- mixer`), el
  proceso acaba con «free(): double free detected» al salir (ya antes de
  0.7.0; la batería completa termina bien). Falta ver si el cierre de la
  captura por app tiene un doble `free` real.
- **Shorts en equipos modestos**: con el directo por software (x264) o en
  modo equipo modesto, el búfer de shorts verticales sólo se prepara si el
  vertical también se emite (`shorts_mode`); si no, el botón lo
  explica. Antes era un segundo 1080p60 en el procesador.
  - Diagnóstico que lo motivó: la voz «robótica» y Kick sin imagen eran la
    subida (~3,5 Mbps) con 1080p60 a 5600 kbps; Kick aceptaba la conexión pero
    no mostraba nada.
- Aviso en el chat si se emite a Kick sin canal (Ajustes → Emisión → Kick →
  Canal) y vuelven los iconos del modo estudio y de «Pasar a directo».

### Pendientes de la ronda de ajustes
- El asistente sólo activa el bitrate dinámico, nunca lo apaga (a
  propósito: es la red de seguridad).

### Asistente de configuración
- Arreglados en 0.6.0: el ping prueba cada dirección (IPv6 roto → IPv4),
  la subida no cuenta el saludo TLS y limita lo pendiente de enviar, la
  bajada respeta `Content-Length`, y hay prueba de `Config::load` con
  instalación nueva. No se ha repetido una prueba real de red.
- La cifra de subida en vivo descuenta lo que sigue en la cola del
  sistema (`TIOCOUTQ`; en Windows no se descuenta).
- Los límites de Cloudflare para la prueba (40 MB de subida, protección
  anti-bots) sólo se probaron con 1–2 MB.

### Kick y seguidores de Twitch
- Arreglados en 0.6.0: revocaciones según su motivo, canal de Kick que se
  refresca, espera al escribir el canal, errores de suscripción de Kick,
  mensajes de Kick agrupados, comentario de `youtube/api.rs`, /comando con
  un solo error y aviso de la categoría vacía en Kick.
- El resultado de Twitch en la línea de informe sale del estado en vivo; un
  error posterior al recargar puede cambiarlo.
- La búsqueda de categorías de Kick sin Twitch usa la API v1 (obsoleta,
  sin fecha de retirada); si falla, prueba el nombre exacto en la v2
  (`/public/v2/categories?name=`). No probado contra Kick de verdad.

### Clips
- Arreglado en 0.6.0: activar/parar «Pistas separadas» en directo ya no
  rehace la mezcla, así que los clips no tienen hueco de audio.

## x264: `tune=zerolatency` se queda (medido el 13-12-2026)

Quitarlo activa lookahead y mbtree, que en teoría dan más calidad por bit en
RTMP. Medido con `gst-launch` y los ajustes de la app (CBR, sin B-frames, GOP
2 s, veryfast) sobre dos escenas sintéticas de 720p60 (fractal con zoom y
carta de ajuste), SSIM frente al original:

| Escena  | kbps | zerolatency | sin él | CPU extra sin él |
|---------|------|-------------|--------|------------------|
| fractal | 2500 | 0,8606      | 0,8649 | +12 %            |
| fractal | 6000 | 0,9008      | 0,9019 | +7 %             |
| carta   | 2500 | 0,9595      | 0,9631 | +16 %            |
| carta   | 6000 | 0,9715      | 0,9726 | +12 %            |

+0,1 a +0,4 dB de SSIM a cambio de un 7-16 % más de CPU, justo en los equipos
sin gráfica que usan x264: no compensa. Pendiente repetirlo con una partida
real (HUD quieto + fondo en movimiento, donde mbtree puede rendir más).
