# Audio por salida (directo / grabación) — plan de implementación

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Cada canal del mezclador elige si va al directo, a la grabación o a los dos; la grabación lleva su propia mezcla (y, opcionalmente, una pista por canal); opción de grabar cada directo.

**Architecture:** El hilo del mezclador calcula, en cada bloque, la contribución de cada entrada una vez y la suma a la mezcla del directo y/o a una segunda mezcla de grabación (con su limitador) que sólo existe mientras se graba. La grabación deja de recibir el audio del reparto común y recibe el de su propia codificación AAC (y las de las pistas por canal) por `Recorder::push_audio`. El escritor de MP4 pasa de una pista de audio a N.

**Tech Stack:** Rust 2024, GPUI/gpui-component, GStreamer (sólo para leer en los tests), el escritor de MP4 propio de `src/engine/recorder.rs`.

**Spec:** `docs/superpowers/specs/2026-12-11-audio-por-salida-design.md`

## Global Constraints

- De serie todo sigue igual: cada canal va a directo y grabación; pistas separadas y «Grabar también cada directo» apagados.
- Configuraciones antiguas se leen sin error con esos valores por defecto (`#[serde(default)]`).
- Cambiar un interruptor se aplica en el siguiente bloque de audio (21 ms), sin reiniciar codificadores.
- Las dos mezclas comparten reloj (`Encoding::started` de la sesión): el audio de la grabación no se desplaza respecto al vídeo.
- Textos en español con `tr("…", "…")` para el inglés. Nunca ejecutar rustfmt.
- Linux, Windows y macOS: nada de esto es código de plataforma.
- Commits terminan en `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`; sólo se hace commit/push cuando el usuario lo pide.

## Review Focus

1. Cambiar un interruptor en mitad de una grabación: ni chasquido ni desfase; las dos codificaciones siguen con el mismo número de bloques (test en la tarea 2).
2. Parar la grabación con el directo en marcha: el audio del directo no se corta ni se reinicia (test en la tarea 5).
3. Grabar sin estar en directo: el audio del MP4 dura lo mismo que el vídeo, ±0,1 s (test en la tarea 5).
4. Quitar un canal de app en mitad de una grabación con pistas separadas: las demás pistas no cambian de contenido; la del canal quitado sigue en silencio (test en la tarea 3).
5. Todos los canales fuera de la grabación: el MP4 conserva una pista de audio (en silencio), y la interfaz lo deja ver con el vúmetro «Grabación» a cero (test en las tareas 2 y 6).

---

### Task 1: Ajustes

**Files:**
- Modify: `src/config.rs` (`AudioSettings`, `AppAudio`, `OutputSettings` y sus `Default`)

**Interfaces:**
- Produces:
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)] #[serde(default)] pub struct Routes { pub stream: bool, pub record: bool }`, `Default` = los dos `true`.
  - `AudioSettings.mic_routes: Routes`, `AudioSettings.system_routes: Routes`, `AppAudio.routes: Routes`.
  - `OutputSettings.record_tracks: bool` (false), `OutputSettings.record_with_stream: bool` (false).
  - `AudioSettings::split_mixes(&self) -> bool`: algún canal activo (micrófono si `mic_enabled`, sistema si `system_enabled`, cada app) con `routes != Routes::default()`.

- [ ] **Step 1: Test** `old_config_routes_everything_everywhere`: un JSON sin estos campos carga con `mic_routes == Routes::default()`, `system_routes == Routes::default()`, `apps[0].routes == Routes::default()`, `!record_tracks`, `!record_with_stream`, `!split_mixes()`. Y `split_mixes_ignores_disabled_channels`: con `mic_enabled = false` y `mic_routes.record = false`, `!split_mixes()`; con `mic_enabled = true`, `split_mixes()`.
- [ ] **Step 2:** `cargo test -p midulive old_config_routes` → falla (no existe `Routes`).
- [ ] **Step 3:** Implementar en `src/config.rs`.
- [ ] **Step 4:** Los dos tests pasan.

### Task 2: Dos mezclas en el mezclador

**Files:**
- Modify: `src/engine/audio.rs` (`AudioInput`, `Mixer`, `process`, tests y los literales `Mixer { … }` de los tests)

**Interfaces:**
- Consumes: nada.
- Produces:
  - `AudioInput::set_routes(&self, stream: bool, record: bool)` (dos `AtomicBool`, por defecto `true`).
  - `AudioInput::set_channel(&self, tag: u8)` (`AtomicU8`, 0 = sin canal propio, p. ej. el audio de un vídeo). Etiquetas: `CHANNEL_MIC = 1`, `CHANNEL_SYSTEM = 2`, apps desde `3`.
  - `pub type RecordSinkFn = Arc<dyn Fn(u8, MediaPacket) + Send + Sync>`; el `u8` es la pista del MP4 (0 = mezcla, 1.. = pistas por canal en el orden pedido).
  - `Mixer::start_record_audio(&self, bitrate_kbps: u32, stems: &[u8], sink: RecordSinkFn) -> Result<()>`: falla si no hay codificación de directo (usa su `started`). `stems` son etiquetas de canal; la pista `i+1` es `stems[i]`.
  - `Mixer::stop_record_audio(&self)`.
  - `Mixer::take_record_peak(&self) -> Option<(f32, f32)>`: `None` si no se graba.
- Approach: `mix_into` pasa a escribir la contribución de la entrada (ya con volumen/silencio y procesado de voz) en un búfer de trabajo; `process` la suma a la mezcla del directo si `stream`, a la de grabación si `record` y se graba, y a la pista del canal si `record` y su etiqueta está en `stems`. La mezcla de grabación y cada pista por canal pasan por su propio `Limiter` (la misma anticipación `LIMITER_LOOKAHEAD`, así `pending_samples` vale igual) y `soft_clip`. El búfer de la entrada se consume una sola vez por bloque aunque vaya a las dos mezclas. Sin grabación, el coste extra es cero (no hay segunda mezcla).

- [ ] **Step 1: Tests** en `audio.rs`:
  - `routes_split_stream_and_record`: dos entradas (A sólo directo, B sólo grabación) con 0.25 y 0.5; tras `process`, la mezcla del directo en `LIMITER_LOOKAHEAD` vale 0.25 y los PCM entregados a la codificación de grabación (capturados con un `Encoding` de prueba o leyendo el búfer de la mezcla de grabación expuesto como `#[cfg(test)]`) valen 0.5.
  - `record_mix_keeps_block_count_when_routes_change` (Review Focus 1): con directo y grabación codificando, alternar `set_routes` entre bloques durante 20 bloques; los paquetes AAC del directo y de la pista 0 tienen los mismos `ts_ms`.
  - `record_audio_runs_silent_when_nothing_goes_to_it` (Review Focus 5): todas las entradas con `record = false`; la pista 0 sigue emitiendo paquetes y `take_record_peak() == Some((0., 0.))`.
  - `stems_follow_channel_tags`: entradas con etiquetas 1 y 3, `stems = [3, 1]`; la pista 1 lleva la entrada 3 y la pista 2 la 1.
  - `stopping_record_audio_leaves_stream_encoding_alone`: tras `stop_record_audio`, la codificación del directo sigue sin hueco en `ts_ms`.
- [ ] **Step 2:** `cargo test -p midulive engine::audio` → fallan los nuevos.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** Todos los tests de `engine::audio` pasan.

### Task 3: Rutas y etiquetas de cada canal

**Files:**
- Modify: `src/engine/app_audio.rs` (`Want`, `apply`, `sync`), `src/engine/core.rs` (`apply_audio`)

**Interfaces:**
- Consumes: `Routes`, `set_routes`, `set_channel`, `CHANNEL_*` (tareas 1 y 2).
- Produces:
  - `AppChannels::channel_tag(&self, app_id: u64) -> u8`: etiqueta estable de una app durante toda la vida del proceso (se asigna la primera vez, desde 3, sin repetir mientras la app siga en los ajustes).
  - `apply_audio` pone rutas y etiquetas al micrófono (`CHANNEL_MIC`), al sistema (`CHANNEL_SYSTEM`, también en los flujos del grupo `System` de `AppChannels`) y a cada flujo de app (su `channel_tag`).
- [ ] **Step 1: Tests** en `app_audio.rs`:
  - `routes_reach_every_stream_of_a_channel`: tras `apply` con la app 7 en `routes.record = false`, todos los flujos de `Group::App(7)` tienen `record` apagado y los del sistema no.
  - `channel_tags_survive_removing_another_app` (Review Focus 4): apps 7 y 9; se quita la 7; `channel_tag(9)` no cambia.
- [ ] **Step 2:** Fallan.
- [ ] **Step 3:** Implementar (rutas también al abrir un flujo nuevo en `sync`, como hoy se hace con el volumen).
- [ ] **Step 4:** Pasan.

### Task 4: MP4 con varias pistas de audio

**Files:**
- Modify: `src/engine/recorder.rs` (`Recorder::start`, `Recorder::push`, nuevo `push_audio`, `Rebase::feed`, `Mp4Writer`, `MovieIndex`, `build_moov_at`, `tkhd`)

**Interfaces:**
- Produces:
  - `Recorder::start(dir, info, headers, request_keyframe, workers, audio_tracks: &[String])`: un nombre por pista de audio; `audio_tracks[0]` es la mezcla.
  - `Recorder::push_audio(&self, track: u8, pkt: &MediaPacket)`; `Recorder::push` ya no acepta audio (lo descarta).
- Approach: `MovieIndex.audio` pasa a `Vec<AudioTrack { index: TrackIndex, first: Option<u64>, last: u64, name: String }>`. En `moov`, un `trak` por pista de audio con `track_id = 2 + i`, `hdlr` con el nombre de la pista, `alternate_group = 1` en todas; la pista 0 con `tkhd` flags `0x7`, las demás `0x2` (en la película, no activas: los reproductores suenan sólo la mezcla). `mvhd.next_track_ID = 2 + n`. Una pista sin muestras no se escribe.
- [ ] **Step 1: Tests** en `recorder.rs` (con `Cursor<Vec<u8>>`, como los existentes):
  - `writes_one_trak_per_audio_track`: 3 pistas con paquetes AAC intercalados; el `moov` tiene 3 `trak` `soun`, con nombres `["Mezcla", "Micrófono", "Spotify"]` en sus `hdlr`, el primero con flags `0x7` y los demás `0x2`.
  - `single_track_recording_is_unchanged`: con una sola pista, el `moov` es idéntico byte a byte al de antes del cambio para la misma entrada (fijar el resultado actual en el test antes de tocar el código).
- [ ] **Step 2:** Fallan.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** Pasan, junto con todos los tests de `engine::recorder`.

### Task 5: La grabación toma su propia mezcla

**Files:**
- Modify: `src/engine/core.rs` (`Hub::forward`, `Hub::sync_headers`, `start_record`, `stop_record`, `Levels`, `levels()`)

**Interfaces:**
- Consumes: `start_record_audio`, `stop_record_audio`, `take_record_peak`, `Recorder::push_audio`, `channel_tag`.
- Produces: `Levels.record: Option<(f32, f32)>` (pico de la mezcla de grabación; `None` sin grabar).
- Approach: `start_record` arranca la grabación con `audio_tracks` = `["Mezcla"/"Mix"]` más, si `config.output.record_tracks`, el nombre de cada canal activo con `routes.record` (micrófono, «Audio del sistema», cada app por su `name`), en ese orden, y llama a `start_record_audio` con sus etiquetas y un `sink` que entrega al `recorder` del `Hub` de la grabación. `stop_record` llama a `stop_record_audio` antes de cerrar el MP4. `Hub::forward` ya no da audio al `recorder`.
- [ ] **Step 1: Tests** en `core.rs` (estilo de `recording_quality_uses_dedicated_high_bitrate_encoder_and_releases_cleanly`; leer el MP4 con `platform::av`):
  - `record_only_audio_matches_video_length` (Review Focus 3): grabar 2 s sin directo; duración de audio y vídeo del MP4 a ±0,1 s.
  - `record_tracks_writes_one_track_per_channel`: con `record_tracks` y dos apps, el MP4 tiene 4 pistas de audio (mezcla, sistema, app 1, app 2; micrófono apagado en el test).
  - `stopping_record_keeps_stream_audio` (Review Focus 2): directo a un servidor falso (`fake_server`) y grabación; tras `stop_record`, los paquetes de audio del directo siguen llegando sin salto en `ts_ms`.
- [ ] **Step 2:** Fallan.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** Pasan, junto con todo `cargo test --workspace`.

### Task 6: Interfaz

**Files:**
- Modify: `src/ui/main_view.rs` (filas del mezclador, `toggle_*`, vúmetro), `src/ui/meters.rs` (una barra doble más para la grabación), `src/ui/settings.rs` (sección Grabación), `src/ui/whats_new.rs`, `src/ui/ui_tests.rs`

**Interfaces:**
- Consumes: `Routes`, `split_mixes`, `Levels.record`.
- Produces: `MainView::toggle_route(&mut self, channel: RouteChannel, output: Output, cx)` con `enum RouteChannel { Mic, System, App(u64) }` y `enum Output { Stream, Record }`.
- Approach: en cada canal, junto al botón de silencio, dos botones pequeños de icono (antena para «Directo», punto de grabar para «Grabación»), con tooltip «Se oye en el directo» / «Se graba»; apagado, el icono atenuado y tachado como los ojos H/V. Si `split_mixes()`, bajo «Salida (máster)» aparece una fila «Grabación» con su vúmetro (`Levels.record`, a cero si no se graba). En Ajustes → Grabación, dos interruptores: «Guardar cada canal en su propia pista (para editar)» y «Grabar también cada directo», con una línea de ayuda cada uno. Novedades: una entrada para la próxima versión (0.5.0) con las tres cosas.
- [ ] **Step 1: Tests** en `ui_tests.rs`:
  - `route_buttons_change_config`: `toggle_route(App(id), Record)` apaga `apps[0].routes.record`; otra vez lo enciende.
  - `record_meter_only_when_mixes_differ` (Review Focus 5): sin cambios no hay `debug_selector("mixer-record")`; con un canal fuera de la grabación sí.
- [ ] **Step 2:** Fallan.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** Pasan; captura de pantalla del mezclador con `$S/uishot2.sh` para revisar los botones.

### Task 7: Grabar cada directo

**Files:**
- Modify: `src/ui/main_view.rs` (`toggle_stream`, `start_stream`, `toggle_record`, nuevo campo `record_by_stream: bool`)

**Interfaces:**
- Consumes: `OutputSettings.record_with_stream`.
- Approach: al iniciar el directo con el ajuste y sin grabar, se inicia la grabación (error → la notificación de siempre, el directo sigue) y `record_by_stream = true`. Al parar el directo, si `record_by_stream`, se para la grabación con la notificación «Grabación guardada». Parar la grabación a mano pone `record_by_stream = false`.
- [ ] **Step 1: Tests** en `ui_tests.rs`: `stream_starts_and_stops_its_recording`, `manual_recording_survives_stream_end`, `no_auto_record_without_setting`.
- [ ] **Step 2:** Fallan.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** Pasan.

### Task 8: Comprobación final

- [ ] `cargo test --workspace` en Linux: todo pasa.
- [ ] Comprobación cruzada de Windows (`cargo check --target x86_64-pc-windows-gnu`): sin errores.
- [ ] App real: un canal de app con un tono sólo en el directo; grabar 10 s; el MP4 no lo tiene (análisis de frecuencias con GStreamer `spectrum` o comparación de niveles) y la pista 0 suena en un reproductor.
- [ ] Con pistas separadas: `gst-discoverer-1.0` lista 1 + N pistas de audio con sus nombres.
