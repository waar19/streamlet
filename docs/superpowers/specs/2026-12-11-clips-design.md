# Clips y shorts: guardar el último minuto del directo

Fecha: 2026-12-11. Rama: `linux-port-phase0` (Streamlet 0.5.0, aún sin publicar).

## Por qué

Durante un directo pasa algo que merece la pena y el streamer quiere quedárselo
**sin parar nada**: pulsa «Short» (o «Clip») y la app guarda lo que acaba de
pasar, como los clips de Twitch. El uso principal es **subirlo tal cual a
YouTube Shorts y TikTok**, sin editar. De ahí salen tres exigencias:

- El short tiene que salir ya en vertical 9:16 y con una duración que esas
  plataformas aceptan (≈ 1 minuto; Shorts admite hasta 3).
- Su audio no puede llevar música con derechos, o YouTube lo reclama y TikTok
  lo silencia. Por eso lleva **el audio de la grabación** (lo que el
  mezclador manda a «Grabación»; ver `2026-12-11-audio-por-salida-design.md`),
  no el del directo.
- Tiene que ser inmediato y no estropear el directo.

## Qué se construye

- **Dos acciones mientras se está en directo:**
  - **Clip:** el último minuto del lienzo horizontal.
  - **Short:** el último minuto del lienzo vertical.
- **Duración:** los últimos 60 s, empezando en el fotograma clave (keyframe)
  anterior. Con los keyframes cada 2 s (ajuste por defecto), dura entre 60 y
  62 s. Si el directo lleva menos de 60 s, se guarda lo que haya desde el
  primer keyframe.
- **Audio:** la mezcla de la grabación (una sola pista AAC, la misma que la
  pista 1 «Mezcla» de una grabación). Durante el directo esa mezcla está
  siempre en marcha, se esté grabando o no.
- **Archivo:** MP4 en la carpeta de grabaciones
  (`config.output.record_dir`), con el nombre
  `«<título> – clip HH-MM.mp4»` o `«<título> – short HH-MM.mp4»` (hora
  local de cuando se pulsó). Ejemplo: `Jugando Elden Ring – short 21-05.mp4`.
  - `<título>` es el del canal de Twitch si hay sesión e información del canal
    (`Twitch.channel.title`). Sin él, el nombre es
    `«Clip AAAA-MM-DD HH-MM-SS.mp4»` / `«Short …»`.
  - Se quitan los caracteres que no valen en nombres de archivo en Linux,
    Windows o macOS (`/ \ : * ? " < > |` y de control), se recortan espacios
    y el título se limita a 80 caracteres.
  - Si el nombre ya existe, se añade ` (2)`, ` (3)`…, como las grabaciones.
- **Interfaz:**
  - En el panel Controles, bajo «Iniciar grabación», una fila con dos botones
    «Clip» y «Short». Sólo activos en directo; «Short» sólo aparece si el
    lienzo vertical está activado (`config.vertical.enabled`). Tooltip:
    «Guarda el último minuto».
  - Al guardar, una notificación «Clip guardado» / «Short guardado» con el
    nombre del archivo; al hacer clic abre la carpeta (igual que «Grabación
    guardada»). Si falla, una notificación de error con el motivo.
  - Atajos de teclado globales de la app para Clip y Short, y dos acciones
    nuevas para los botones extra del ratón (`MouseAction::SaveClip`,
    `MouseAction::SaveShort`). Los atajos de teclado funcionan con la ventana
    delante; los botones del ratón, fuera de la app sólo en macOS por ahora
    (en Linux y Windows aún no se capturan).
  - Una entrada en las novedades de 0.5.0.

## Objetivos, no objetivos y lo que lo haría un fracaso

**Objetivos:** guardar al momento, sin cortes ni bajadas de calidad en el
directo; short listo para subir; audio sin lo que el streamer quitó de la
grabación.

**No objetivos (por ahora):**
- Duración configurable, o elegir el tramo a posteriori.
- Clips cuando no se está en directo (por ejemplo, sólo grabando).
- Subir el clip a YouTube o TikTok desde la app.
- Recortar el horizontal a vertical: el short sale del lienzo vertical que ya
  diseña el streamer.
- Usar la API de clips de Twitch.
- **Atajos globales** (que funcionen con la app en segundo plano). Decisión
  del usuario: van en un proyecto propio después, que servirá también para
  escenas y micro. Aquí los atajos son los de la app (con la ventana delante).

**Sería un fracaso aunque funcione si:**
- Guardar un clip congela la interfaz, el audio o el envío del directo.
- El short lleva la música que el streamer quitó de la grabación.
- El directo arranca más lento o falla por culpa del búfer.
- Se gasta GPU en el vertical cuando el lienzo vertical está desactivado.
- El MP4 no se puede subir tal cual a YouTube o TikTok (sin vídeo
  reproducible desde el primer fotograma, audio desfasado, duración rara).

## Cómo funciona hoy (lo que se reutiliza)

- Cada lienzo que se emite tiene un `Pipeline` en `src/engine/core.rs`
  (`ensure_pipeline`): un codificador y un `Hub` que reparte los paquetes
  codificados al `broadcaster` (RTMP) y al `recorder`. El lienzo vertical sólo
  tiene codificador si hay un destino vertical activo; va siempre en H.264. El
  horizontal va en el códec de los ajustes (H.264 o HEVC).
- El audio del directo llega a los hubs por `AudioFanout`. La mezcla de la
  grabación sale del `Mixer` (`start_record_audio` / `stop_record_audio`,
  `src/engine/audio.rs`) con su propio limitador y codificador AAC, alineada en
  tiempo con la del directo (mismo `started`). Hoy sólo funciona mientras se
  graba y su salida va a `Recorder::push_audio`.
- `Recorder` → `Rebase` → `Mp4Writer` (`src/engine/recorder.rs`) escribe MP4
  propios: espera al primer keyframe, rebasa los tiempos a cero y escribe el
  índice. El nombre de archivo único sale de una función con `local_timestamp`.

## Enfoques considerados

1. **Búfer en memoria (elegido por el usuario).** Mientras se está en directo,
   cada lienzo guarda en un búfer circular los paquetes ya codificados de los
   últimos ~62 s (vídeo de su hub y AAC de la mezcla de la grabación). Al
   pulsar, se toma una copia del búfer y se escribe a MP4 en un hilo aparte.
   Instantáneo, sin recodificar, ≈ 45 MB de RAM por lienzo a 6 Mbps.
2. **Búfer en disco.** Ir escribiendo el último minuto a trozos en un temporal
   y cortar al pulsar. Menos RAM y sobrevive a un cierre inesperado, pero
   escribe sin parar todo el directo y añade limpieza de temporales y disco
   lleno, para casi ninguna ventaja: un minuto cabe de sobra en memoria.
3. Descartados: guardar fotogramas sin comprimir y codificar al pulsar
   (decenas de GB por minuto) y la API de clips de Twitch (sólo Twitch, sin
   vertical, con el audio del directo).

## Decisiones del diseño

- **Los clips nunca llevan fuentes que sólo van a Twitch** (alertas de
  Twitch). Decisión del usuario: el short tiene que verse como la grabación.
- **De dónde sale el vídeo de cada búfer:**
  - Del `Pipeline` normal del lienzo (`session.pipelines[canvas]`), que no
    dibuja las fuentes sólo de Twitch.
  - Si en directo no hay pipeline normal para ese lienzo (Twitch es el único
    destino con Enhanced Broadcasting o con su codificador propio de reserva;
    o, en el vertical, Dual Format sin otro destino vertical), se arranca uno
    normal sólo para el búfer, sin `broadcaster`. Cuesta una codificación más
    en GPU.
  - Optimización permitida, no obligatoria: si la configuración no tiene
    fuentes sólo de Twitch (`Config::has_twitch_only_sources`), en lugar de
    arrancar otro codificador se puede tomar la pista de la sesión de Twitch
    que codifica ese lienzo a su tamaño completo. El constructor decide si
    compensa sacar esa pista del flujo multipista.
  - **Clip** (horizontal) sólo está disponible si algún destino activo emite
    el lienzo horizontal; emitiendo sólo en vertical, el botón se desactiva y
    no hay búfer horizontal.
  - **Short** está disponible siempre que `config.vertical.enabled`.
  - Los codificadores extra para el búfer se arrancan en segundo plano después
    de empezar el directo: no lo retrasan ni lo hacen fallar. Si no se pueden
    abrir, el botón correspondiente queda desactivado con un tooltip que lo
    explica, y el directo sigue.
  - Si cambian las cabeceras del códec (tamaño del vertical, bitrate que
    reinicia el codificador…), el búfer se vacía y vuelve a empezar en el
    siguiente keyframe; si el vertical se desactiva en mitad del directo, su
    búfer y su codificador extra se cierran.
- **Un búfer por lienzo**, alimentado desde su hub con los paquetes de vídeo
  (y sus cabeceras/SPS-PPS, que el MP4 necesita) y con el AAC de la mezcla de
  la grabación. No guarda el audio del directo.
- **Recorte por tiempo:** se descartan los paquetes más viejos que
  `60 s + intervalo de keyframes` respecto al último; al guardar, el clip
  empieza en el último keyframe que queda a ≥ 60 s del final (o en el primero
  si no hay tanto). El audio empieza en ese mismo instante.
- **La mezcla de la grabación corre durante todo el directo.** Empieza al
  iniciar la transmisión (o al empezar a grabar, lo que pase antes) y se para
  cuando ya no hay ni directo ni grabación. Su salida va a la vez al búfer de
  cada lienzo y, si se graba, al grabador. Las pistas por canal (stems) siguen
  existiendo sólo mientras se graba con «Pistas separadas».
- **El vertical se codifica durante todo el directo si
  `config.vertical.enabled`**, aunque no haya destino vertical, para que
  «Short» funcione siempre (ver arriba de dónde sale). Si está desactivado,
  no hay búfer vertical ni botón «Short».
- **Escribir el MP4 fuera de los hilos de audio, vídeo y la interfaz.** La
  copia del búfer al pulsar debe ser barata (clonar referencias a paquetes, no
  bytes, si los paquetes ya son compartidos).
- **Se reutiliza el escritor de MP4 actual** con una sola pista de audio
  (`Mp4Writer::new`), y `Rebase` para que el archivo empiece en cero.

## Lo que se deja al constructor

- La estructura exacta del búfer (dónde vive, cómo se engancha al `Hub` y a la
  mezcla de grabación) y la forma de compartir la mezcla de grabación entre
  grabador y búferes.
- Las teclas concretas de los atajos, siempre que no choquen con los
  existentes (`src/ui/mod.rs`) ni con copiar/pegar en campos de texto.
- El aspecto exacto de la fila de botones, dentro del estilo del panel.
- Cómo se prueba sin red ni GPU, siguiendo los tests de `core.rs` (servidor
  RTMP falso, `record_test_config`) y de `ui_tests.rs`.
