# gpui-pre 0.3.12 parcheado

Copia de `gpui-pre` 0.3.12 (crates.io) con dos cambios de rendimiento y un zoom de la
interfaz. Sólo incluye lo necesario para compilar la librería (sin ejemplos, tests ni
benchmarks). Archivos tocados: `src/tab_stop.rs`, `src/view.rs`, `src/window.rs`,
`src/text_system/line_layout.rs`, `src/interactive.rs` y `src/platform.rs`.

## 1. Registro de elementos enfocables (`tab_stop.rs`)

Cada elemento que sigue un `FocusHandle` (todos los `Button` de gpui-component, inputs,
sliders, switches…) se registra en el `TabStopMap` de la ventana en **cada frame**, también
los de las vistas cacheadas, que se repiten desde el frame anterior. El original insertaba
cada uno en un `SumTree` ordenado (`insert_or_replace`), aunque ese orden sólo se consulta
al pulsar Tab. En Midulive eso era ~la mitad de la CPU de cada repintado.

Ahora el registro sólo añade el nodo a un `Vec` y `next`/`prev` ordenan bajo demanda.
El resultado de `next`, `prev` y `tab_stop_count` es el mismo (comprobado con una prueba
diferencial aleatoria contra la implementación original: grupos, handles repetidos y
repetición de frames).

Medido con `cargo test --release ui_frame_costs -- --ignored --nocapture`:
frame del preview 250 → 156 µs; vúmetros 245 → 155 µs.

## 2. Vistas cacheadas anidadas (`view.rs`, `window.rs`, `line_layout.rs`)

Al rehacer una vista cacheada, GPUI forzaba `refreshing` en toda su descendencia: las
vistas cacheadas que contenía se rehacían siempre, aunque no hubieran cambiado. Por eso
el panel inferior de Midulive, cuyas cinco columnas son vistas cacheadas, las rehacía
todas cuando cambiaba una sola (los kbps de los destinos, cada segundo en directo).

La causa era de contabilidad: el estado de una vista cacheada guarda sus rangos (hitboxes,
dispatch tree, layouts de texto, operaciones de escena…) en índices del frame en que se
preparó. Si su contenedor se reutiliza, esos datos se copian a otra posición del frame
siguiente y los índices guardados quedan obsoletos.

Ahora:

- Al reutilizar un tramo (`Window::reuse_prepaint` / `reuse_paint`), los estados de las
  vistas cacheadas que contiene se trasladan a la copia (todos los índices se desplazan
  igual porque la copia es contigua). Si alguna longitud no cuadra (p. ej. cambió la
  generación de fuentes), no se trasladan y la vista se rehará.
- Dentro de una vista que se rehace, una cacheada se reutiliza sólo si no está sucia, su
  clave (bounds, máscara, estilo de texto, opacidad) es la misma y sus rangos de prepaint
  y de paint son del frame anterior (`drawn_at` / `painted_at`). Fuera de ese caso, como
  antes.

Lo comprueban los tests `live_tick_only_rebuilds_the_live_stats` (sólo se rehacen las
columnas que cambian) y `a_reused_dock_column_keeps_its_clicks` (una columna reutilizada
mientras se rehace el panel sigue recibiendo clics y abre su menú).

## 3. Zoom de la interfaz (`window.rs`, `interactive.rs`, `platform.rs`)

Ajustes → General → Tamaño de la interfaz agranda toda la ventana a la vez, como el zoom
de un navegador. GPUI sólo escala lo que se mide en `rem`, y Midulive mide muchas cosas en
píxeles, así que el zoom va en la ventana: `Window::set_ui_zoom(z)` multiplica el factor de
escala de la pantalla por `z` y divide por `z` el tamaño de la ventana y la posición del
ratón. Todo se dibuja `z` veces más grande y nítido, y el tamaño de la ventana no cambia.

Lo que viene del sistema o va a él pasa por la conversión, y nada más:

- Los eventos del sistema (`on_input`): `PlatformInput::zoomed_out` divide sus posiciones y
  los desplazamientos en píxeles. Los que GPUI se reenvía a sí mismo ya están en puntos de
  la interfaz y no se tocan.
- El tamaño, la escala y el ratón al cambiar la ventana (`read_platform_metrics`).
- La posición del texto para el método de entrada (IME) y `character_index_for_point`.
- `show_window_menu`, `set_client_inset` y `set_client_corner_radii` (decoraciones propias).

`Window::bounds()` sigue en puntos de la pantalla. Algunos menús de gpui-component lo usan
como tamaño disponible: con zoom alto, un menú muy abajo puede no darse la vuelta.

Lo comprueba el test `interface_size_zooms_the_whole_window`.

## 4. Zonas de control de la ventana en vistas cacheadas (`window.rs`)

En Windows, la barra de título dice al sistema dónde se arrastra la ventana y dónde están
minimizar, maximizar y cerrar (`insert_window_control_hitbox`). Al reutilizar una vista
cacheada, `reuse_paint` copiaba del frame anterior los listeners, cursores y demás, pero no
esas zonas: la barra de Midulive, que casi nunca cambia, las perdía a los pocos segundos y
la ventana ya no se podía arrastrar ni cerrar con la X. `PaintIndex` cuenta ahora también
`window_control_hitboxes` y `reuse_paint` las copia.

## Al actualizar gpui-kit

Si gpui-kit pasa a otra versión de `gpui-pre`, el parche deja de aplicarse (cargo avisa de
que no se usa). Borra `vendor/gpui-pre` y la sección `[patch.crates-io]` de `Cargo.toml`, o
vuelve a copiar la nueva versión y aplica de nuevo los cambios (buscan «Midulive» en los
comentarios de `view.rs`, `window.rs` y `line_layout.rs`, y `tab_stop.rs` entero; el zoom,
`ui_zoom` en `window.rs` y `platform.rs`, y `zoomed_out` en `interactive.rs`; las zonas
de control, `window_control_hitboxes_index` en `window.rs`).
