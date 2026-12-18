# Audio por salida: directo y grabación

## Para qué

Poder elegir, canal por canal del mezclador, si un sonido sale en el directo,
en la grabación o en los dos. El caso que lo motiva: la música suena en el
directo de Twitch, pero la grabación queda sólo con la voz y el juego (para
subirla después sin problemas de derechos, o editarla sin música).

## Objetivos

- Dos interruptores por canal (micrófono, audio del sistema y cada canal de
  app): **Directo** y **Grabación**. De serie, los dos encendidos: nada cambia
  para quien no los toque.
- La grabación lleva su propia mezcla, en la pista de audio principal del MP4.
- Opcional, para quien edita (la opción B como ajuste): **Ajustes → Grabación →
  «Guardar cada canal en su propia pista (para editar)»**, apagado de serie.
  Encendido, el MP4 lleva la pista 1 con la mezcla de la grabación (la que
  suena en cualquier reproductor) y una pista más por canal que va a la
  grabación, con su nombre («Micrófono», «Audio del sistema», «Spotify»…).
- Cambiar un interruptor en mitad de un directo o una grabación se aplica al
  momento, sin cortar nada.
- Grabar el directo entero sin pensar en ello: **Ajustes → Grabación →
  «Grabar también cada directo»**, apagado de serie. Encendido, la grabación
  empieza al iniciar la transmisión y se guarda al terminarla. Si ya se estaba
  grabando antes de salir en directo, sigue esa misma grabación. El archivo
  lleva la imagen del directo y el audio de la mezcla de grabación (por
  ejemplo, voz y juego sin la música), listo para editar.
- Funciona igual en Linux, Windows y macOS: es código del mezclador común.

## Fuera de alcance (por ahora)

- La «pista VOD» de Twitch (que el vídeo guardado en Twitch tampoco lleve la
  música): el hueco existe en `enhanced.rs`, pero es otro paso.
- Distintas mezclas por destino del directo (todos los destinos comparten la
  mezcla del directo).

## Lo que no debe pasar

- Que la grabación se desincronice del vídeo, o el directo pierda audio, por
  tener dos mezclas.
- Que alguien grabe sin audio sin darse cuenta: si un canal no va a la
  grabación, tiene que verse.

## Enfoques considerados

- **A (elegido): dos interruptores por canal.** Dos mezclas, una pista en la
  grabación. Simple de entender y el MP4 suena igual en cualquier reproductor.
- B: A más pistas separadas en el MP4. Muchos reproductores sólo suenan la
  primera pista, así que no vale como único modo. **Se incluye como ajuste
  opcional** sobre la A: la pista 1 sigue siendo la mezcla completa.
- C: el modelo de OBS, con 6 pistas numeradas asignadas a canales y salidas.
  Lo más flexible y lo más confuso; descartado.

## Cómo se construye

**Hoy:** el mezclador suma todas las entradas en una sola mezcla, la pasa por
el limitador, la codifica en AAC una vez y `AudioFanout` la reparte a todos los
lienzos; la grabación toma el audio de ahí, junto al directo.

**Cambio:**

1. **Ajustes.** Cada canal guarda `stream` y `recording` (por defecto `true`):
   en `AudioSettings` para micrófono y sistema, y en cada `AppAudio`. Las
   configuraciones antiguas se leen con los dos encendidos.
2. **Mezclador.** Cada `AudioInput` lleva dos indicadores atómicos (directo,
   grabación). En cada bloque, `mix_into` suma la entrada en la mezcla del
   directo, en la de la grabación o en las dos, leyendo su búfer una sola vez.
   Cada mezcla tiene su propio limitador.
3. **Codificación.** Cada codificación AAC dice de qué mezcla sale. Mientras
   se graba hay siempre una codificación de la mezcla de grabación, con el
   mismo reloj que la del directo; su audio va sólo a la grabación.
   (Decisión del constructor: grabar siempre desde su propia mezcla, aunque
   coincida con la del directo, evita cambiar de fuente de audio en mitad del
   archivo. Cuesta un codificador AAC más mientras se graba, que es poco.)
4. **Grabación.** La grabación deja de tomar el audio del reparto común y toma
   el de su codificación. Sirve tanto si la grabación tiene su propio
   codificador de vídeo como si comparte el del directo.
5. **Interfaz.** En cada canal del mezclador, dos botones pequeños junto al
   silencio, como los ojos H/V de las fuentes: «Directo» (icono de antena) y
   «Grabación» (icono de grabar), con tooltip. Apagado se ve tachado o
   atenuado. Si algún canal no va a las dos salidas, bajo «Salida (máster)»
   aparece un segundo vúmetro, «Grabación», para ver qué se está grabando.
6. **Pistas separadas (ajuste opcional).** Con el ajuste encendido y mientras
   se graba, cada canal que va a la grabación se codifica también solo (un
   AAC por canal, después de su volumen y silencio, sin pasar por el
   limitador de la mezcla), con el mismo reloj. El escritor de MP4 propio
   (`recorder.rs`) pasa de una pista de audio a varias: la 1 es la mezcla
   (marcada como predeterminada) y las demás llevan el nombre del canal en su
   `udta`/`hdlr`. Un canal que se añade o se quita en mitad de la grabación
   no cambia las pistas de ese archivo: el ajuste y la lista de canales se
   leen al empezar a grabar (decisión del constructor: un MP4 no puede añadir
   pistas a medias; lo que cambie se nota en la grabación siguiente).
7. **Grabar cada directo (ajuste).** `OutputSettings.record_with_stream`
   (por defecto `false`). Al iniciar la emisión con el ajuste encendido, se
   llama a `start_record` si no se está grabando, y se recuerda que la
   grabación la empezó el directo; al detener la emisión sólo se para la
   grabación que empezó el directo (una que el usuario empezó a mano antes
   sigue hasta que la pare él). Si la grabación no puede empezar, el directo
   sigue y se avisa como cualquier error de grabación.
8. **Novedades.** Una línea más en las novedades de la próxima versión.

## Pruebas

- Mezclador: una entrada sólo al directo no aparece en la mezcla de grabación
  y al revés; las dos mezclas avanzan con el mismo reloj.
- Grabación: un MP4 grabado con la música sólo en el directo no tiene esa
  señal (prueba con tonos de frecuencias distintas por canal).
- Ajustes: una configuración antigua carga con los dos interruptores
  encendidos y sin pistas separadas.
- Grabar cada directo: con el ajuste, iniciar y parar la emisión inicia y
  para la grabación; sin él, no; una grabación empezada a mano no se para al
  terminar el directo.
- Pistas separadas: el MP4 tiene 1 + N pistas de audio con sus nombres, la 1
  predeterminada, y GStreamer (`discoverer`) las lee todas.
- Interfaz: los botones cambian la configuración y el vúmetro de grabación
  aparece sólo cuando las mezclas difieren.

## Lo que queda al constructor

Nombres concretos, dónde vive el segundo limitador, y cómo se cablea el
receptor de audio de la grabación en `Hub`/`Recorder`, siempre que el audio de
la mezcla de grabación no llegue nunca a los destinos del directo.
