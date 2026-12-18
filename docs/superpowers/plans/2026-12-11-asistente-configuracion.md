# Asistente de primera configuración — plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:executing-plans (inline). Steps use checkbox (`- [ ]`) syntax.

**Goal:** Un asistente (primer arranque y Ajustes) que detecta el equipo, mide la conexión y recomienda resolución, fps, bitrate y codificador.

**Architecture:** Lógica pura y comprobable en `src/setup/` (recomendación, detección, prueba de velocidad); ventana GPUI en `src/ui/setup_wizard.rs` que la usa desde hilos en segundo plano y aplica a `Config` igual que Ajustes.

**Tech Stack:** Rust, GPUI (gpui_kit), rustls (`twitch::http::tls_connect`), `sysinfo` 0.31, `platform::hw`.

**Spec:** `docs/superpowers/specs/2026-12-11-asistente-configuracion-design.md`

## Global Constraints
- Comandos de prueba: `MIDULIVE_CONFIG_DIR=$S/run/testcfg MIDULIVE_LOG_DIR=$S/run/testlogs cargo test -p midulive <filtro>` (S = scratchpad).
- Textos en `tr("es", "en")`; nada de tokens ni datos del usuario en la prueba de velocidad.
- Sin commits (el usuario los pide aparte). Nunca rustfmt.
- Debe compilar para Windows (`--target x86_64-pc-windows-gnu`) sin avisos.
- Las pruebas no abren conexiones de red (las de red van `#[ignore]`).

## Review Focus
1. Subida muy baja (< 2 Mbps) o 0 (prueba fallida): sin pánicos ni divisiones por cero; recomienda 480p o avisa — test en Task 1.
2. Varios destinos con topes distintos (Twitch 8.500 + YouTube 51.000): usa el tope menor y multiplica el coste — test en Task 1.
3. Sin red durante la prueba: error legible y se puede seguir sin medir — test en Task 4.
4. Aplicar en directo: no cambia nada y lo dice — test en Task 4.
5. Config existente: no se abre el asistente sola; una nueva sí, en lugar de Novedades — test en Task 4.

---

### Task 1: Recomendación (pura)

**Files:** Create `src/setup/mod.rs`, `src/setup/recommend.rs`; `mod setup;` en `src/main.rs`.

**Interfaces — Produces:**
- `pub struct Hardware { pub hardware_encoder: Option<String>, pub cores: usize }`
- `pub struct Speed { pub down_mbps: f64, pub up_mbps: f64, pub ping_ms: f64, pub jitter_ms: f64 }`
- `pub struct Activities { pub game: bool, pub music: bool }`
- `pub struct Recommendation { pub width: u32, pub height: u32, pub fps: u32, pub video_kbps: u32, pub encoder: EncoderKind, pub dynamic_bitrate: bool, pub upload_used_mbps: f64, pub upload_budget_mbps: Option<f64>, pub warnings: Vec<String> }`
- `pub fn recommend(hw: &Hardware, speed: Option<&Speed>, destinations: &[Platform], audio_kbps: u32, act: Activities) -> Recommendation`

- [ ] Tests (rojo → verde):
  - `hardware_and_fast_upload_give_1080p60`: hw, up 50, 1 destino Twitch → 1920×1080@60, 6000 kbps, H264Hardware.
  - `two_destinations_double_the_cost_and_take_the_lowest_cap`: hw, up 20, [Twitch, YouTube] → `upload_used_mbps` ≈ 2×(6000+160)×1.05/1000, video ≤ 8500.
  - `slow_upload_steps_down`: hw, up 5, game → 720p30 o menos, uso ≤ 75 % de 5 − 0,1.
  - `tiny_or_failed_upload_warns`: up 0.5 y up 0.0 → 480p30, aviso de subida; sin pánico.
  - `software_encoder_caps_by_cores`: sin hw, 4 núcleos, up 50 → 720p30, H264Software; 12 núcleos → 720p60.
  - `no_speed_test_uses_hardware_only`: speed None → 1080p60 con hw y aviso «no se midió».
  - `high_ping_warns_for_the_game`: ping 120 → aviso de juego; sin game → sin aviso.
  - `tight_budget_turns_on_dynamic_bitrate`.

### Task 2: Detección del equipo

**Files:** Create `src/setup/system.rs`; `sysinfo = "0.31"` en `Cargo.toml`.

**Interfaces — Produces:**
- `pub struct SystemInfo { pub os: String, pub session: Option<String>, pub cpu: String, pub cores: usize, pub ram_gb: f64, pub gpus: Vec<GpuLine>, pub encoder: Option<String>, pub notes: Vec<String> }`
- `pub struct GpuLine { pub name: String, pub encoders: String }`
- `pub fn detect() -> SystemInfo` (bloqueante) y `pub fn hardware(&self) -> recommend::Hardware`.
- Puros: `fn ram_gb(bytes: u64) -> f64`, `fn from_report(report: &platform::hw::Report) -> (Vec<GpuLine>, Option<String>, Vec<String>)` (no macOS).

- [ ] Tests: `gpu_lines_name_the_encoder_that_will_be_used` (Report de prueba con NVIDIA NVENC + AMD VA-API → encoder «NVENC (…)»); `no_hardware_encoder_falls_back_to_x264_note`; `ram_in_gigabytes`; ignorado `detect_reads_this_machine`.

### Task 3: Prueba de velocidad

**Files:** Create `src/setup/speed.rs`.

**Interfaces — Produces:**
- `pub enum Progress { Ping, Download(f64), Upload(f64), Done(Speed), Failed(String) }`
- `pub fn run(tx: async_channel::Sender<Progress>, stop: Arc<AtomicBool>)` (hilo).
- Puros: `fn mbps(bytes: u64, secs: f64) -> f64`, `fn upload_size(probe_mbps: f64) -> usize` (≈6 s, 1–40 MB), `fn ping_stats(samples_ms: &[f64]) -> (f64, f64)` (mediana, variación media absoluta).

- [ ] Tests: `megabits_per_second`, `upload_size_targets_six_seconds_within_limits`, `ping_stats_take_median_and_jitter`, ignorado `speed_test_against_cloudflare`.

### Task 4: Ventana del asistente, primer arranque y Ajustes

**Files:** Create `src/ui/setup_wizard.rs`; modify `src/ui/mod.rs`, `src/ui/main_view.rs` (primer arranque), `src/ui/settings.rs` (botón), `src/config.rs` (`#[serde(skip)] pub fresh: bool`).

**Interfaces — Produces:** `pub fn open(main: WeakEntity<MainView>, window, cx)`; `SetupWizard` con `step`, `system: Option<SystemInfo>`, `test: TestState`, `activities`, `recommendation()`, `apply(cx) -> Result<(), String>`.

- [ ] Tests (gpui):
  - `wizard_walks_the_three_steps` (debug selectors `setup-step-0/1/2`, `setup-next`, `setup-back`).
  - `apply_changes_canvas_bitrate_and_encoder` (inyecta SystemInfo y Speed de prueba).
  - `apply_while_live_changes_nothing`.
  - `skipping_the_speed_test_still_recommends`.
  - `a_failed_speed_test_says_so_and_lets_you_go_on`.
  - `fresh_install_opens_the_wizard_not_the_news` / `existing_config_opens_neither_wizard`.
  - `settings_has_a_setup_wizard_button`.

### Task 5: Novedades, batería, Windows, .deb, revisión

- [ ] Entrada «Asistente de configuración» en 0.5.0 con test.
- [ ] `cargo test --workspace`, comprobación de Windows, `./scripts/package-deb.sh` + `sha256sum -c`.
- [ ] Revisión final con revisor nuevo; una pasada de correcciones.
