# Asistente de primera configuración (Streamlet 0.5.0)

## Para qué
Al instalar Streamlet, quien empieza no sabe qué resolución, fps ni bitrate
usar, ni si su conexión aguanta el directo mientras juega y escucha música.
El asistente lo decide por esa persona con datos de su equipo y de su conexión,
y explica por qué.

El usuario pidió:
- detectar el sistema, el hardware y el software;
- recomendar la mejor configuración;
- medir la subida y la bajada teniendo en cuenta el stream, un juego como
  Fortnite y música en Spotify.

No contestó a las preguntas del diseño («Sí, dale»): todo lo demás son
decisiones mías, marcadas como **Decisión**.

## Objetivos
1. Primer arranque, con un archivo de configuración nuevo: se abre el asistente
   en vez de «Novedades».
2. Siempre disponible desde Ajustes → «Asistente de configuración».
3. Tres pasos:
   - **Tu equipo:** sistema, procesador, memoria, tarjetas gráficas y
     codificador que se usará, más los avisos de software que falta.
   - **Tu conexión:** ping, bajada y subida medidas, más lo que harás a la vez
     (juego en línea, música).
   - **Recomendación:** resolución, fps, bitrate de vídeo, codificador y
     bitrate dinámico; cuánto ocupa todo en tu subida; avisos; botones
     «Aplicar» y «Dejar como está».
4. La prueba de velocidad se puede saltar, y la recomendación sale igual
   (sólo con el equipo, avisando de que no se midió la conexión).

## Fuera de alcance
- Elegir el micrófono o las fuentes de captura; configurar cuentas o destinos.
- Prueba contra el servidor de ingesta de cada plataforma.
- macOS: compila, pero su detección es mínima.

## Antiobjetivos
- Cambiar nada sin que se pulse «Aplicar».
- Aplicar en pleno directo o grabación: igual que en Ajustes, se pide parar.
- Mandar datos del usuario a terceros: la prueba sólo envía bytes de relleno.

## Decisiones (mías)
- **Prueba de velocidad.**
  - Servidores públicos de Cloudflare (`speed.cloudflare.com`: `__down`, `__up`), sin cuenta.
  - Ping: 8 aperturas de TCP al puerto 443 (mediana y variación).
  - Bajada: GET de hasta 25 MB o 8 s.
  - Subida: un POST de prueba de 1 MB estima la velocidad; luego un POST
    calibrado para unos 6 s (1–40 MB), cronometrado hasta la respuesta, para no
    contar lo que se queda en el búfer del sistema.
  - La interfaz dice que se mide con Cloudflare.
- **Consumo de las actividades.**
  - Juego en línea: 0,1 Mbps de subida y 0,3 de bajada, y pide ping bajo.
  - Música: 0,32 Mbps de bajada.
  - Casillas «Juego en línea (Fortnite…)» y «Música (Spotify…)», marcadas de entrada.
- **Presupuesto de subida.**
  - Se usa como mucho el 75 % de la subida medida, menos lo del juego.
  - Cada destino activo es una copia del stream: el coste es
    (vídeo + audio) × 1,05 × destinos.
  - El bitrate por destino también se limita al máximo de la plataforma más
    restrictiva (`Platform::max_bitrate_kbps`).
- **Escalera de calidad.** Bitrate ideal y mínimo de cada peldaño:

  | Peldaño | Ideal (kbps) | Mínimo (kbps) |
  |---|---|---|
  | 1080p60 | 6000 | 4500 |
  | 1080p30 | 4500 | 3500 |
  | 720p60 | 4500 | 3000 |
  | 720p30 | 3000 | 2000 |
  | 480p30 | 1500 | 800 |

  - Se elige el peldaño más alto cuyo mínimo cabe en el presupuesto y que el
    codificador aguanta.
  - Con codificador por hardware, cualquiera. Por software (x264): hasta 720p60
    con 8 núcleos o más, y hasta 720p30 con menos.
  - Bitrate = mín(ideal, presupuesto por destino, tope de la plataforma).
- **Codificador.** `H264Hardware` si `platform::hw` encuentra uno; si no,
  `H264Software`.
- **Bitrate dinámico.** Se recomienda activarlo si el presupuesto es menor que
  1,5 veces lo que se usa.
- **Avisos.**
  - Ping > 80 ms o variación > 30 ms: el juego puede ir a tirones.
  - Subida insuficiente incluso para 480p: emitir a menos destinos.
  - Bajada < lo de las actividades + 1 Mbps.
  - Sin codificador por hardware: instalar el driver o plugin
    (`platform::hw` ya trae las notas).
- **Primer arranque.** `Config::load` marca `fresh` (no se guarda) cuando no
  existía el archivo. Ese arranque abre el asistente y no «Novedades».
- **Dónde va el código.**
  - Lógica sin interfaz en `src/setup/` (`recommend.rs`, `system.rs`, `speed.rs`).
  - La ventana en `src/ui/setup_wizard.rs`.
  - Detección con `sysinfo` (ya está en `Cargo.lock`, 0.31) y `platform::hw`.

## Lo que queda al constructor
Textos exactos, el diseño visual de los pasos dentro del estilo de la app, y el
reparto en funciones.
