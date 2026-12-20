# Rendimiento de vídeo, audio y red en Windows

Investigación iniciada el 15-12-2026. Las medidas siguientes se hicieron con
Streamlet en el mismo portátil (Radeon 780M + RTX 4060). No demuestran que una
ruta de GPU sea la causa de las bajadas de bitrate.

## Prueba de Fortnite del 19 de diciembre

Durante los primeros 13 minutos a 854×480 y 30 FPS, WGC y NVENC mantuvieron
30 FPS sin descartes. Hubo 66 cambios del objetivo de vídeo, 22 a la baja.
La media ponderada del objetivo fue 601 kbps. Esta cifra no mide la capacidad
de subida. La RTX alcanzó 89 °C y registró limitación térmica. Los porcentajes
de GPU incluyen al juego.

La estimación para el próximo directo ahora exige 40 intervalos consecutivos
con cola en todos los destinos. Un intervalo intermedio reinicia la racha.
El control durante la emisión pide tres muestras recientes para colas leves
y mantiene las respuestas urgentes por pérdidas o crecimiento brusco.
El registro `Escrituras RTMP` resume cada diez segundos las esperas al
escribir, incluido TLS, y el máximo de paquetes pendientes al terminar una
escritura. Los recuentos de 250 ms están incluidos en los de 50 ms. Comparar
las ventanas con `Bitrate dinámico`. Una espera local no identifica por sí sola
la causa ni mide la latencia hasta el espectador.

### Comparar dos perfiles sin emitir

Con el juego en primer plano, iniciar PresentMon 2 para el PID del juego con
`--qpc_time --no_track_input` y guardar el CSV. Usar un directorio nuevo de
`MIDULIVE_LOG_DIR` por toma. Repetir el mismo tramo con
`--selftest --window-phases --window HWND --secs 12 --timing-tsv`, primero
con `--720p60` (4500 kbps) y luego con `--1080p60` (6000 kbps).
Ambos perfiles explícitos graban H.264 local con la calidad de emisión.
El micrófono y los destinos están desactivados. Cada toma tiene siete fases.

```powershell
.\scripts\analyze-windows-frames.ps1 -Csv .\present.csv -Log .\720p60\midulive.log -GamePid $game.Id
```

El análisis usa la cadena de presentación principal, los tiempos visibles
positivos de PresentMon y el QPC de inicio del cuadro. Excluye los dos
primeros segundos de cada fase y los segundos con pérdida de foco.
Revisar la cobertura (suma de tiempos visibles sobre tiempo analizado),
el número de segundos y los cambios de escena antes de comparar tirones.

### Resultados locales del 19 de diciembre

Una pasada por perfil desde el mismo punto de la repetición, con el juego en
primer plano. Ejecutable local con ThinLTO, sin audio, sin destinos de red y
con traza de tiempos activada. El proceso de diagnóstico no abre la interfaz
completa. CPU normalizada a los 16 procesadores lógicos. Para los recursos se
usaron los últimos 10 s de cada una de las dos fases de grabación de 12 s.
Para la cadencia se usaron todas las muestras de cada etapa y la tabla de
duraciones de vídeo del MP4.

| Medida | 720p60 | 1080p60 |
| --- | ---: | ---: |
| Captura WGC, FPS | 51,89 | 51,31 |
| Salida de NVENC, FPS | 51,91 | 51,33 |
| Cuadros MP4 / duración en segundos | 1208 / 23,250 | 1194 / 23,245 |
| FPS del MP4 | 51,96 | 51,37 |
| Duración de cuadro p99 / máxima en el MP4, ms | 31 / 44 | 29 / 42 |
| Cuadros de más de 33,33 ms / más de 50 ms en el MP4 | 10 / 0 | 6 / 0 |
| Descartes del grabador | 0 | 0 |
| CPU del proceso | 0,84 % | 0,81 % |
| RAM residente media, MiB | 593 | 599 |
| Uso de codificación de la RTX, equipo completo | 5,98 % | 12,51 % |
| Temperatura media de la RTX, °C | 87,3 | 88,1 |

En la traza de llegada al grabador hubo un intervalo de más de 50 ms en
cada pasada. Los tiempos que quedaron escritos en el vídeo no superaron
ese umbral. La limitación térmica estuvo activa en las 20 muestras de cada
perfil. El primer punto medido, la salida de captura, ya estaba por debajo
de 60 FPS. Sin permiso para PresentMon faltan los FPS visibles del juego
y la comparación con el tramo sin captura. No se puede atribuir el déficit
a Fortnite, al controlador o al capturador con estas dos mediciones.

### Prototipo de captura de Windows con marcas de tiempo nativas

`scripts/bench-wgc` es un banco Rust independiente. Requiere el entorno de
desarrollo GStreamer de Windows y, para codificar, los plugins D3D11 y NVENC.
Usar el índice DXGI de la NVIDIA del equipo y el HWND de la ventana deseada.
El ejemplo compara el intervalo predeterminado con cero en cada sesión.

```powershell
cargo build --locked --manifest-path scripts/bench-wgc/Cargo.toml --target-dir target/bench-wgc
$ventana = (Get-Process -Name FortniteClient-Win64-Shipping | Where-Object MainWindowHandle | Select-Object -First 1).MainWindowHandle
foreach ($intervalo in 'default','0','0','default') {
    .\target\bench-wgc\debug\streamlet-bench-wgc.exe $ventana 1 4 $intervalo --nvenc
}
```

El [intervalo mínimo de WGC](https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.graphicscapturesession.minupdateinterval)
se configura sólo en la sesión de prueba. En Windows sin esta propiedad,
usar `default`. Sin `--nvenc`, el banco mide sólo 300 intervalos de entrega
tras el calentamiento. Con `--nvenc` mide 600 y conserva las texturas hasta
que GStreamer las libera. WGC y GStreamer comparten el dispositivo D3D11.
La conversión a NV12 y la salida H.264 de 1920×1080 a 6000 kbps se hacen
sin una etapa explícita de descarga a RAM. Se descarta el vídeo codificado.
No hay mezcla de escenas, audio, grabación ni red.

En la sonda `--nvenc` se ignoran las marcas `SystemRelativeTime` repetidas o anteriores a la última
aceptada. El PTS conserva los intervalos originales. Las tasas de entrada
y salida usan el reloj monotónico de llegada y omiten sus primeros 45 cuadros
respectivos. Una marca nueva no garantiza que cambien los píxeles.
La sonda no limita a 60 el número de envíos si la fuente produce más.
Antes de integrarla hay que evaluar el límite por perfil, los cambios de
tamaño y el coste con movimiento durante el juego y con la escena completa.

Resultados del 19 de diciembre tras terminar la compilación. Fortnite en
reposo, adaptador 1 (RTX 4060), cuatro texturas y la sonda en perfil de
desarrollo. CPU normalizada a los 16 procesadores lógicos y memoria residente
del proceso de la sonda entre los segundos 3 y 7 (15 muestras por pasada).
El percentil 99 mide intervalos entre salidas de NVENC, no latencia de red.

| Intervalo mínimo | Entregas/s | Marcas nuevas/s | FPS H.264 | Enviados / codificados | P99 salida | CPU | RAM MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Predeterminado (16 ms) | 49,26 | 47,95 | 47,93 | 629 / 629 | 37,74 ms | 0,26 % | 121,8 |
| 0 ms | 84,96 | 60,04 | 60,07 | 457 / 457 | 27,78 ms | 0,42 % | 121,1 |
| 0 ms | 85,50 | 59,99 | 60,02 | 454 / 454 | 27,07 ms | 0,52 % | 120,5 |
| Predeterminado (16 ms) | 49,63 | 47,65 | 47,59 | 618 / 618 | 37,04 ms | 0,24 % | 121,0 |

No hubo PTS inválidos ni pausas de salida mayores de 50 ms después del
calentamiento. En las dos pasadas con intervalo cero se filtraron 176 y 179
marcas repetidas en los 600 intervalos analizados. Al fijar el número de
entregas, las pasadas con intervalo cero duran menos. Esta comparación
evalúa una propiedad de la captura nativa con la ventana en reposo. No
permite atribuir los 51–52 FPS de la repetición anterior a esa propiedad
ni mide los FPS que ve el jugador.

### Prueba integrada de WGC en Windows

Con `STREAMLET_NATIVE_WGC=1` en el proceso, el vídeo directo de una ventana
intenta usar la fuente nativa y compartir la misma textura BGRA entre la
vista previa y la entrada del conversor. Conserva la validación del LUID
de NVENC. El resto del pipeline usa los parámetros del perfil de salida.
Si la API no está disponible, cambia el tamaño de la ventana o la fuente
se queda sin salida dos segundos, se reintenta con la fuente D3D11 de
GStreamer. El motor sigue pudiendo pasar a RAM cuando deja de ser viable
la ruta directa. Al omitir la variable se mantiene la fuente de GStreamer.

Para medir imágenes diferentes, `motion` dibuja un contador de 12 bits en
código Gray a 60 Hz. `read_motion` lo decodifica del MP4 terminado y cuenta
repeticiones, saltos y retrocesos. Los saltos incluyen todo lo ocurrido
desde la presentación del patrón en Windows hasta el MP4. No localizan
por sí solos la etapa que omitió cada imagen.

Con el runtime de GStreamer en PATH, y en dos consolas locales, iniciar
primero la ventana del patrón. Se cierra automáticamente tras 180 s.

```powershell
cargo build --locked --manifest-path scripts/bench-wgc/Cargo.toml --target-dir target/bench-wgc
.\target\bench-wgc\debug\motion.exe 180
```

En la segunda consola, con `$exe` apuntando al ejecutable que se evalúa,
usar un directorio nuevo. La prueba crea archivos de grabación locales sin
destinos de transmisión ni audio. Verifica la captura compartida y el
restablecimiento de la vista previa. Los intervalos P99 de la tabla del
script son de PTS y los FPS usan el reloj de llegada a la etapa.

```powershell
$hwnd = (Get-Process motion).MainWindowHandle
.\scripts\bench-windows-wgc.ps1 -Executable $exe -Window $hwnd -OutDir target/comparacion | Format-Table
Get-ChildItem target/comparacion/*/midulive-selftest/*.mp4 | ForEach-Object {
    .\target\bench-wgc\debug\read_motion.exe $_.FullName
}
```

Para reproducir vídeo real en bucle, añadir un MP4 H.264 como segundo
argumento de `motion` y omitir el lector de contadores. El decodificador
sólo abre la pista de vídeo. Usar `-RamFallback` para añadir una segunda
capa temporal y comprobar la transición de la captura directa a la común.

#### Resultados en el portátil del 19 de diciembre

En el perfil de compilación `test`, con la RTX limitada por temperatura, se
grabó el contador de 640×360 a 60 Hz, con salida 1080p60 a 6000 kbps.
Seis segundos con vista previa y seis sin ella. El tiempo útil del MP4
depende del arranque. El lector no encontró repeticiones, retrocesos ni
códigos ilegibles en las cuatro tomas. Un salto del contador tampoco
prueba que Windows llegara a presentar en pantalla la imagen omitida.

| Pasada | Fuente | Cuadros MP4 | Cambios visibles/s | Saltos de PTS >50 ms | P99 de PTS |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 | Nativa inicial | 600 | 52,69 | 0 | 36 ms |
| 2 | GStreamer | 390 | 34,33 | 5 | 51 ms |
| 3 | GStreamer | 425 | 37,41 | 3 | 50 ms |
| 4 | Nativa ajustada | 601 | 52,87 | 0 | 34 ms |

En la cuarta toma, el reloj de salida se alineó una sola vez con la sesión.
La amplitud del desfase de PTS entre NVENC y la salida pasó de 19 ms en la
primera toma a 1 ms. Durante los dos intervalos completos de 5 s de la
cuarta toma, ningún cuadro se filtró por marca repetida ni por el límite
del perfil. La salida de 60 FPS sigue sin estar garantizada. La CPU y la
memoria variaron entre pasadas y no se estableció un ahorro reproducible.

En una prueba adicional a 854×480 y 30 FPS, se filtraron 110 entregas por
el límite del perfil durante los primeros cinco segundos. Al añadir una
segunda capa se activó la ruta por RAM y se restauró la vista previa al
terminar. El MP4 contenía 436 cuadros sin intervalos de más de 50 ms ni
marcas de tiempo no crecientes.

#### Reproducción de un MP4 de Fortnite

Se reprodujo en bucle la grabación anterior de aproximadamente 51 FPS,
sin audio. Dos parejas de tomas cortas con el orden invertido y siete
segundos por fase, incluyendo una fase grabando con vista previa y otra
sin ella. La ventana del reproductor no es una partida y no se sincronizó
el inicio de cada toma con un cuadro concreto del vídeo. Las cifras de FPS
de esta tabla usan el número de cuadros y la duración de la pista de vídeo
del MP4 terminado. P99 procede de los PTS del grabador. CPU normalizada
a 16 procesadores lógicos y RAM residente del proceso de Streamlet en los
segundos 3 a 7 de cada fase de grabación.

| Pasada | Fuente | Cuadros / segundos | FPS MP4 | P99 | >50 ms | CPU | RAM MiB |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | Nativa con cola adicional | 656 / 13,282 | 49,39 | 34 ms | 0 | 0,96 % | 623,2 |
| 2 | GStreamer | 502 / 13,241 | 37,91 | 47 ms | 1 | 0,85 % | 620,8 |
| 3 | GStreamer | 499 / 13,261 | 37,63 | 49 ms | 1 | 0,82 % | 620,5 |
| 4 | Nativa sin cola adicional | 652 / 13,382 | 48,72 | 34 ms | 0 | 0,74 % | 622,0 |

En la primera toma se perdió el primer cuadro al llenarse la cola entre
el divisor y el conversor. En la última se usó el hilo de entrega de
`appsrc` directamente, manteniendo la cola de la vista previa. Los 655
cuadros del divisor llegaron a NV12, incluido el primero. Al terminar la
medición se contaron 654 a la salida de NVENC y 652 en el MP4. El grabador
no informó de descartes. Los contadores se toman en etapas distintas
y no se demostró entrega de extremo a extremo de cada cuadro al cerrar.
Hubo limitación térmica de la RTX en las 40 muestras. Las diferencias de
CPU, RAM y FPS entre las dos variantes nativas no permiten aislar el efecto
de quitar la cola.

La compilación sin la cola adicional también repitió el patrón de 60 Hz.
Se leyeron los 595 cuadros del archivo a 51,95 cambios por segundo, con
92 valores omitidos, sin repeticiones ni retrocesos. En la repetición del
perfil de 480p con relevo a RAM se filtraron 128 entradas por el límite
del perfil durante los primeros cinco segundos. Se grabaron 434 cuadros en
14,438 s (30,06 FPS) con intervalo máximo de 50 ms. Quedan pendientes
una partida con movimiento, el cambio de tamaño de ventana en caliente y
la sincronización con audio. En estas pruebas no se abrió el micrófono ni
se midieron los FPS del juego.

### Consumo en modo Juego con la aplicación en segundo plano

La prueba local de ahorro se activa con `STREAMLET_GPU_ECO=1`. En modo
Juego, mientras Streamlet no tenga el foco, se limita la descarga de la
vista previa compartida a 5 FPS (3 bajo presión sostenida). Al ocultarse
sigue habiendo una petición por segundo para el respaldo. Antes de emitir
o grabar, se filtran también las ventanas y pantallas de la vista previa
en memoria D3D11, antes de la descarga a RAM. Este último filtro se retira
al iniciar una salida o volver al primer plano. No cambia el perfil del
vídeo enviado a NVENC.

Para repetir la comparación con el mismo ejecutable, pasar
`-Routes native,eco,eco-p2` a `scripts/bench-windows-wgc.ps1`. Las tres
rutas usan WGC nativa. La última añade la variable de diagnóstico
`STREAMLET_NVENC_P2=1` para probar P2 en una sola pasada en tiempo real.
Se verifica el preset en el registro. El ajuste normal conserva P4.
Cada carpeta contiene `gpu.csv` con porcentajes de los motores 3D,
codificación y copia del PID de Streamlet. Se toma el motor más ocupado
de cada tipo por adaptador. Las columnas de potencia y temperatura de
NVML son de toda la tarjeta NVIDIA. Si un sensor falta, su celda queda
vacía. Los registros distinguen cada etapa y se omiten los dos primeros
segundos de cada una al comparar. No sumar porcentajes de motores distintos.

Con Fortnite en reposo se obtuvieron unos 30 FPS de entrada y salida en
las tres tomas iniciales de 1080p60. Con la previa visible, la variante
de ahorro redujo el uso 3D de la Radeon por Streamlet de 0,94 % a 0,28 %
y el de la RTX de 0,33 % a 0,12 %. Cambiar además de P4 a P2 redujo el
uso del motor de codificación de 6,27 % a 3,53 %. La potencia media de
la RTX pasó de 22,81 a 23,74 W en esas dos últimas tomas. Son cinco
muestras por fase en orden fijo. No se demostró un ahorro de potencia
por cambiar el preset ni se midió la calidad visual de P2.

El patrón de `motion.exe` admite una frecuencia de entrada explícita,
por ejemplo `motion.exe 180 --fps=120`. Al codificar a 60 es normal omitir
valores del contador de 120. Usar los cambios observados por segundo y
el mínimo de los segundos completos del MP4 para distinguir una media
alta de una cadencia sostenida.

En otra ronda con Fortnite en reposo se invirtió el orden (ahorro y
después nativa) y se añadió el filtro antes de la descarga de la previa.
Cada dato de GPU es la media de los segundos 3 a 6 de la fase correspondiente.
El archivo abarca las dos fases de grabación, con y sin previa.

| Ruta | Radeon 3D solo previa | Radeon 3D grabando con previa | RTX 3D grabando con previa | RTX total con previa | MP4 FPS | P99 PTS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Nativa | 6,78 % | 0,78 % | 0,33 % | 23,42 W / 69,0 °C | 30,08 | 34 ms |
| Ahorro | 2,81 % | 0,28 % | 0,13 % | 23,12 W / 68,5 °C | 30,03 | 50 ms |

Sin intervalos de más de 50 ms. El ahorro de trabajo 3D se repitió, pero
el P99 empeoró en esta toma y no hay evidencia de menor temperatura sostenida.
El contador de limitación térmica por software de NVIDIA también avanzó con
Streamlet cerrado. La prueba con el juego en reposo no mide FPS de juego.

### Marcas repetidas y cambios de imagen

Con el contador de 120 FPS, alternando el orden, se midieron 45,46 y
58,82 cambios/s (ahorro, nativa) y 41,41 y 58,35 (nativa, ahorro). En ambas
rondas resultó más rápida la segunda toma. No se puede atribuir esa
diferencia al ahorro. Para comprobar los píxeles antes de filtrar por tiempo,
usar sólo con el HWND del patrón de `motion.exe` el siguiente comando.

```powershell
target/bench-wgc/debug/streamlet-bench-wgc.exe $hwnd 1 4 0 --counter
```

La sonda descarga y lee el contador sin codificar ni guardar vídeo. Ese
coste sólo existe en el diagnóstico. Tras 45 entregas de calentamiento,
en 480 intervalos se observaron 75 marcas repetidas en la RTX y 69 en
la Radeon. En todos esos casos cambió la imagen. En la RTX hubo 70,33
cambios/s frente a 59,34 avances de reloj/s. En la Radeon fueron 68,38
y 58,55 respectivamente. No se presupone que todas las fuentes se comporten así.

La variante experimental `eco-clock` añade `STREAMLET_WGC_ARRIVAL=1` a
`eco`. Usa el instante de llegada a FrameArrived para asignar como máximo
una textura por intervalo del perfil. Tolera hasta 3/4 de intervalo de
retraso antes de saltar al intervalo actual. Sigue descartando retrocesos
de Windows y no produce cuadros durante una pausa. No compara píxeles en
producción. Un cuadro aceptado con marca repetida puede tener la misma
imagen, por lo que hay que leer el MP4 con `read_motion.exe`.

Prueba local con el mismo ejecutable de desarrollo, contador a 120 FPS,
1080p60, P4, ahorro activo y seis segundos por fase. Para reproducirla
usar `-Routes eco-clock,eco,eco-clock -Seconds 6 -Profile 1080p60` y medir
los tres archivos con el lector. El mínimo y el recuento de segundos
excluyen la última fracción de segundo.

| Reloj | Cambios/s en MP4 | Mínimo por segundo | Segundos con ≥60 | RTX con previa | RTX sin previa |
| --- | ---: | ---: | ---: | ---: | ---: |
| Llegada 1 | 59,83 | 59 | 9/11 | 23,86 W | 18,33 W |
| SystemRelativeTime | 59,48 | 57 | 7/11 | 23,47 W | 15,61 W |
| Llegada 2 | 59,74 | 59 | 8/11 | 24,17 W | 16,47 W |

Sin repeticiones visuales, retrocesos ni barras ilegibles en 2072 cuadros.
La tercera toma aceptó 149 entregas con marca repetida en sus primeros
diez segundos. En las tres tomas el P99 de los intervalos de presentación
del MP4 fue 17 ms. Las llegadas físicas al grabador alcanzaron un P99 de
35 ms en la tercera toma. El reloj no elimina esa variación. La RTX promedió
68 °C en las tres fases de grabación con previa. Siempre se ocultó la
previa después de grabar con ella visible, así que las diferencias de
potencia pueden depender del orden y de la frecuencia de la tarjeta.
Mantener el reloj como opción de prueba hasta validar movimiento de juego,
sincronía audiovisual y estabilidad térmica en sesiones largas.

Como control con entrada lenta, la última grabación de Fortnite en reposo
con `eco-clock` dio 30,04 FPS en WGC y 30,05 en el MP4. P99 de 34 ms,
sin intervalos de más de 50 ms ni PTS inválidos. Durante la grabación con
previa se midió 0,26 % de 3D en la Radeon y 0,14 % en la RTX para Streamlet.
La tarjeta NVIDIA completa promedió 23,50 W y 68 °C con la previa visible,
y 17,70 W y 66 °C al ocultarla. Son cuatro lecturas por fase en orden fijo.

### Demoras cada cinco segundos en una repetición de Fortnite

El 19 de diciembre la toma inicial de 49,433 s a 1080p60 dio 59,92 FPS.
Hubo siete intervalos de llegada al grabador superiores a 50 ms entre
5,016 y 35,083 s, separados por unos cinco segundos. El máximo fue
78,59 ms. En esos mismos cuadros el tiempo de presentación (PTS) avanzó
16 o 17 ms. Contarlos como siete congelaciones en pantalla sería incorrecto.

Se midió el coste de los informes de WGC, NV12, NVENC, salida y MP4
con el contador de alta resolución de Windows (QPC). Con la consola
redirigida por PowerShell, los primeros cuatro ciclos completos de control
sumaron entre 36,05 y 63,70 ms de trabajo por ciclo en los cinco hilos.
Entre 35,50 y 63,24 ms correspondieron a escrituras síncronas en
`stderr`. Los tiempos de distintos hilos pueden solaparse. Se excluyó
el resto de ese control porque Fortnite volvió a la sala.

En Windows la copia de consola pasa ahora por una cola independiente de
256 mensajes. Si se llena, se omite esa copia y el registro en archivo
conserva su propia cola. En la toma larga el coste acumulado medio fue
0,30 ms por ciclo. En los 250 ms siguientes al inicio de cada informe WGC
el mayor intervalo de llegada al grabador fue 31,54 ms en 29 ciclos.

Para repetir con Fortnite en primer plano, sin emisión ni audio, asignar
a `$hwnd` el identificador actual de la ventana de Fortnite y elegir una
carpeta nueva. Cada fase de grabación dura 75 s y las demás 15 s.

```powershell
$exe = 'dist/thermal-test/Streamlet/bin/streamlet-async.exe'
.\scripts\bench-windows-wgc.ps1 -Executable $exe -Window $hwnd `
  -OutDir target/fort-long-02 -Routes eco-clock -Profile 1080p60 `
  -Seconds 15 -RecordSeconds 75
```

El banco separa intervalos de llegada (`ArrivalOver50ms`) y de presentación
(`Over50ms`). La traza `*.timing.events.tsv` guarda inicio y fin de los
informes, las consultas de espacio y los puntos de control del MP4 para
cruzarlos con `*.timing.tsv` mediante QPC.

Se decodificaron los 7459 cuadros del MP4 de 148,833 s grabado con NVENC P4.
Media de 50,11 FPS, P99 de presentación de 34 ms y mínimo de 42 cuadros
en un segundo. Ninguno de los 148 segundos completos alcanzó los 60.
La captura WGC y NVENC rondaron los 50,12 FPS sin descartes de cola.
Fortnite mantuvo el foco en las 150 muestras. El desfase de PTS entre
salida y MP4 fue constante en los 7459 cuadros emparejados.

| Segundo del MP4 | Llegada WGC (ms) | Llegada a salida (ms) | Llegada a MP4 (ms) | Salto de PTS en MP4 (ms) |
| ---: | ---: | ---: | ---: | ---: |
| 5,600 | 50,40 | 50,44 | 50,48 | 50 |
| 7,533 | 32,72 | 34,11 | 51,04 | 33 |
| 58,450 | 68,60 | 68,87 | 69,22 | 67 |
| 97,700 | 55,34 | 56,95 | 57,52 | 50 |

Ninguno de estos cuatro intervalos cruzó un evento instrumentado.
Tres ya superaban los 50 ms en WGC. El de 7,533 s cruzó el umbral entre
salida y MP4 y conservó 33 ms de presentación. Sólo el de 58,450 s
superó 50 ms de presentación. Sin medir las presentaciones del juego
no se puede distinguir una demora de Fortnite de una demora de captura.

Medias del proceso y de la tarjeta tras excluir los dos primeros segundos
de cada fase. CPU normalizada a 16 procesadores lógicos. La carga 3D
corresponde a Streamlet y los vatios y grados a toda la RTX.

| Fase | CPU | RAM (MiB) | 3D RTX | 3D Radeon | RTX (W) | RTX (°C) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Motor sin fuente | 0,23 % | 522 | 0,00 % | 0,00 % | 34,85 | 88,44 |
| Grabando con previa | 1,10 % | 692 | 0,16 % | 0,18 % | 33,34 | 88,18 |
| Grabando sin previa | 1,08 % | 688 | 0,10 % | 0,00 % | 33,43 | 88,11 |

La RTX ya estaba limitada térmicamente antes de capturar y siguió así en
las 150 muestras de grabación. El muestreo independiente de NVIDIA dio
97,3 % y 96,7 % de carga global en las dos fases. La toma corta se hizo
en otro tramo y con la RTX a unos 86,5 °C. El orden fijo de las fases y
las distintas condiciones iniciales impiden atribuir una mejora térmica
o el cambio de FPS al ajuste de registro.

### Comparación de la Radeon 780M y la RTX 4060 Laptop en Fortnite

La escena de prueba contiene una sola ventana. El compositor usa la Radeon
por Vulkan en ambos casos. Se eligió el dispositivo de captura y conversión
según el LUID del codificador y se verificaron el adaptador, el formato
NV12 y la memoria D3D11 a la entrada. Windows puede transferir imágenes
entre adaptadores antes de que WGC entregue la textura al proceso.

* `eco-clock` usa la RTX con NVENC P4. Es la referencia de esta comparación.
* `eco-amf` selecciona [AMD AMF H.264](https://gstreamer.freedesktop.org/documentation/amfcodec/amfh264enc.html)
  con el ajuste de velocidad en la Radeon. Para probarlo fuera del banco,
  añadir `STREAMLET_DIRECT_ENCODER=amf` a las opciones de `eco-clock`.
  La preferencia sólo se aplica al vídeo H.264 directo por hardware.
  El respaldo por RAM conserva su selección habitual. En el arranque puede
  aparecer NVENC como codificador de respaldo incluso cuando se usa AMF.
  Comprobar la línea `Vídeo D3D11 directo` y las filas AMF o NVENC del TSV.

El banco rechaza un cambio imprevisto de ruta. Para repetir, ejecutar
cada comando por separado, sin directo, con la misma ventana en primer
plano y carpetas nuevas. En cada pasada dejar la repetición en pausa en
04:40 y reanudarla 19 s después de la marca `FASE proceso`. La grabación
comienza unos 29 s después de reanudar. Se grabaron 75 s con vista
previa en segundo plano y 75 s con la previa oculta, sin audio ni red.

```powershell
$exe = 'dist/thermal-test/Streamlet/bin/streamlet-dual.exe'
$opts = @{ Executable = $exe; Window = $hwnd; Profile = '1080p60'; Seconds = 12; RecordSeconds = 75 }
.\scripts\bench-windows-wgc.ps1 @opts -Routes eco-amf -OutDir target/dual-amd-02
.\scripts\bench-windows-wgc.ps1 @opts -Routes eco-clock -OutDir target/dual-nv-02
```

Windows mostró el proceso de Fortnite en el motor 3D de NVIDIA.
En una consulta por PID, Streamlet usó el motor `Video Codec 0` de la
Radeon con AMF y `VideoEncode` de NVIDIA con NVENC. El primer contador
es genérico y no figura en la columna de codificación dedicada del CSV.
Un cero en esa columna de AMD no demuestra inactividad del motor.

Resultados del 19 de diciembre con el mismo ejecutable, objetivo de 6000
kbps y 1080p60. Primero AMF y luego NVENC. En las 150 muestras de cada
toma Fortnite mantuvo el foco y la captura compartida permaneció activa.

| Medida | Radeon con AMF | RTX con NVENC |
| --- | ---: | ---: |
| Cuadros decodificados | 8965 | 8939 |
| Duración entre primer y último PTS | 149,700 s | 149,150 s |
| FPS de reproducción | 59,880 | 59,926 |
| Segundos completos con al menos 60 cuadros | 141/149 | 143/149 |
| Cuadros en el peor segundo | 54 | 55 |
| Intervalos de presentación >50 ms | 2 | 1 |
| Máximo de presentación | 67 ms | 84 ms |
| Descartes de cola y grabador | 0 | 0 |
| Mediana de WGC al grabador | 18,60 ms | 4,02 ms |
| P95 de WGC al grabador | 27,50 ms | 4,73 ms |
| CPU del proceso sobre 16 procesadores lógicos | 0,72 % | 0,64 % |
| RAM del proceso | 624 MiB | 601 MiB |
| Motor 3D de la Radeon usado por Streamlet | 5,33 % | 0,11 % |
| Motor 3D de la RTX usado por Streamlet | 0,00 % | 0,14 % |
| Carga total de la RTX | 97,12 % | 97,69 % |
| Potencia de la RTX | 36,90 W | 34,54 W |
| Temperatura media de la RTX | 87,74 °C | 88,14 °C |
| Temperatura en los últimos 30 s | 88,63 °C | 88,11 °C |

FPS calculados con los intervalos entre PTS del MP4. La columna FPS del
banco usa el tiempo de llegada QPC, que puede variar unas centésimas.
Se agruparon los cuadros posteriores al primero en segundos completos
(0, 1000], (1000, 2000] y así sucesivamente. Al comparar consecutivos
en gris a 320×180, ninguno fue idéntico en las dos tomas. Esta prueba
no mide la calidad de compresión ni los FPS presentados por el juego.

Los tiempos internos usan la diferencia de QPC entre las sondas WGC y
MP4 por secuencia, tras verificar que el desfase de PTS se mantiene dentro
de 1 ms. Excluyen el trabajo previo de Windows, la escritura física del
archivo y la red. Las pausas de presentación superiores a 50 ms ya se
observaban en WGC. La más larga con NVENC ocurrió a los 83,85 s.

Las medias de la tarjeta completa proceden de NVIDIA cada tres segundos
(50 y 51 lecturas). La RTX ya promediaba 86,29 y 88,58 °C en los nueve
segundos anteriores a cada grabación. El límite térmico estuvo activo en
las dos. El orden fijo y las diferencias de partida impiden atribuir los
0,40 °C de diferencia media a AMF. Tampoco hay lectura de temperatura ni
potencia de la Radeon. Mantener NVENC por su menor latencia interna y
dejar AMF como opción experimental. No se reprodujo la caída anterior a
50 FPS en este tramo con ninguna de las rutas.

### Límites de Fortnite con NVENC el 19 de diciembre

Se repitió el protocolo anterior con `eco-clock` y NVENC H.264 P4 a
1080p60 y 6000 kbps. Se usó la cámara Partida a 1× desde 04:40, con
Fortnite a 1920×1200 y sincronización vertical desactivada. Se grabaron
150 s locales por límite, sin audio ni red, en el orden de la tabla.
Las 150 muestras de cada toma mantuvieron el foco y la captura compartida.
Los resultados locales están en `target/cap-{60,90,120}-01`.

| Medida | 60 FPS | 90 FPS configurados | 120 FPS |
| --- | ---: | ---: | ---: |
| Cuadros decodificados | 8922 | 8957 | 8939 |
| Duración entre primer y último PTS | 149,417 s | 149,300 s | 149,183 s |
| FPS del MP4 | 59,705 | 59,987 | 59,913 |
| Segundos completos con al menos 60 cuadros | 116/149 | 147/149 | 138/149 |
| Cuadros en el peor segundo | 55 | 59 | 58 |
| Intervalos de presentación >25 ms | 39 | 2 | 13 |
| Intervalos de presentación >50 ms | 2 | 0 | 0 |
| Intervalo máximo de presentación | 84 ms | 33 ms | 34 ms |
| CPU de Streamlet sobre 16 procesadores lógicos | 0,55 % | 0,77 % | 0,65 % |
| RAM de Streamlet | 599 MiB | 630 MiB | 600 MiB |
| Carga media de la RTX | 79,53 % | 92,56 % | 98,38 % |
| Potencia media de la RTX | 39,48 W | 52,33 W | 39,43 W |
| Frecuencia gráfica media | 1775 MHz | 2068 MHz | 1639 MHz |
| Temperatura media en los 9 s previos | 78,11 °C | 73,67 °C | 86,48 °C |
| Temperatura media de la RTX | 86,35 °C | 86,04 °C | 86,99 °C |
| Temperatura media en los últimos 30 s | 86,48 °C | 86,28 °C | 87,88 °C |
| Temperatura máxima muestreada | 87,61 °C | 87,46 °C | 88,12 °C |
| Tiempo con limitación térmica de software de NVIDIA | 126,94/148,11 s | 56,44/147,16 s | 146,27/146,72 s |

El menú salta de 60 a 120. Para la segunda pasada se reinició el juego
con `FrameRateLimit=90.000000` en `GameUserSettings.ini`. El archivo
conservó 90 aunque el selector mostraba 60. En 29 ventanas de unos 5 s,
las entregas de WGC antes de filtrar promediaron 59,97, 88,75 y 89,31
por segundo respectivamente, sumando las aceptadas y las filtradas.
Con 90 variaron entre 86 y 90, con 120 entre 78,7 y 101. Es una comprobación
indirecta. Sin PresentMon se desconoce la tasa presentada por el juego.
Al terminar se verificó el límite original de 120 en el archivo.

Se decodificaron los tres MP4 completos. El P99 de los intervalos fue
17 ms en los tres y no hubo descartes de cola o grabador. Las dos pausas
largas con límite de 60 ya aparecían en WGC a los 75,65 y 89,53 s.
El ajuste de 90 produjo la grabación más regular y el mayor consumo medio
de la RTX. Ninguna pasada sostuvo 60 cuadros en todos los segundos.

Las medias de NVIDIA usan 51, 50 y 50 lecturas de la tarjeta completa,
alineadas por QPC con las fases de grabación. El tiempo de limitación usa
la diferencia del contador `sw_thermal_slowdown` entre la primera y la
última lectura. A 120 la tarjeta ya estaba caliente y tuvo limitación
durante casi toda la toma. Una sola pasada por ajuste con distintas
temperaturas iniciales impide atribuir las diferencias de potencia y
temperatura únicamente al límite. Para comprobar el efecto térmico,
alternar el orden y repetir con temperaturas de partida similares.

### Cinco minutos con Fortnite configurado a 90 FPS y filtro en FrameArrived

El 19 de diciembre se probó `streamlet-early.exe` con `eco-clock`,
`-Seconds 12 -RecordSeconds 150 -Profile 1080p60` y NVENC P4 a 6000 kbps.
La captura nativa filtra las entregas sobrantes en `FrameArrived` antes de
encolarlas. El hilo de vídeo relaciona una vez el origen de la captura con
el reloj del pipeline. En modo ahorro, bajo presión de GPU y en segundo
plano, la previa compartida baja de tres descargas por segundo a una.
La previa oculta conserva una descarga por segundo para el respaldo.

La misma repetición se reanudó desde 04:40 con cámara Partida a 1×.
El arranque del proceso tardó unos 8 s más y la grabación empezó cerca
de 05:17. Se grabaron 150 s con previa en segundo plano y 150 s con ella
oculta, sin audio ni red. En las 300 muestras hubo foco y captura compartida.
El archivo de Fortnite conservó 90 tras reiniciar y el menú mostraba 60.
En 59 intervalos completos de diagnóstico, WGC recibió unas 86,01 entregas/s
antes del filtro, que evitó encolar 7704 texturas. No se midieron los FPS
presentados por el juego. Se restauró y verificó el límite original de 120.

| Medida en la prueba larga | Resultado |
| --- | ---: |
| Cuadros decodificados / duración entre PTS | 17 941 / 299,250 s |
| FPS del MP4 / mínimo en un segundo | 59,950 / 58 |
| Segundos con al menos 60 cuadros | 285/299 |
| Intervalo P99 / máximo | 17 / 50 ms |
| Intervalos >25 ms / >50 ms | 14 / 0 |
| Descartes de cola y grabador | 0 |
| CPU / RAM del proceso | 0,64 % / 684 MiB |
| Carga total / potencia media de la RTX | 95,64 % / 37,05 W |
| Temperatura media / máxima de la RTX | 87,59 / 88,64 °C |
| Temperatura media en los últimos 30 s | 88,06 °C |
| Lecturas de NVIDIA por debajo de 85 °C | 0/100 |

El intervalo de 50 ms a los 23,816 s ya aparece en WGC. Al decodificar el
MP4 no hubo pares consecutivos idénticos en gris a 320×180. La media en
los 9 s previos fue 84,08 °C frente a 73,67 °C en la toma corta anterior.
El contador de limitación térmica de software avanzó 295,65 s en 296,12 s
entre lecturas. La potencia media bajó de 39,04 a 35,07 W entre mitades,
mientras la temperatura subió de 87,22 a 87,96 °C. No se puede atribuir el
menor consumo al filtro. Para aislar el coste de Streamlet, medir también
el mismo tramo sin captura, con temperaturas iniciales comparables.
Datos locales en `target/early-90-01`.

### Fortnite solo y con NVENC P4 o P2, 19 de diciembre

Tres pasadas consecutivas de cinco minutos en el mismo portátil, en ese
orden. Se reanudó la misma repetición desde 04:40 a 1× con cámara Partida
unos 29 s antes de medir. Fortnite tenía 90 FPS en el archivo tras reiniciar,
aunque su menú mostraba 60 y saltaba directamente a 120. Se restauró y
verificó el valor original de 120. No se midieron los FPS presentados.

Con el mismo `streamlet-early.exe`, usar `scripts/bench-windows-wgc.ps1`
con `-Seconds 12 -RecordSeconds 150 -Profile 1080p60`. Reposicionar la
repetición antes de cada ejecución. Usar `-Routes eco-clock` para P4
con multipasada predeterminada y `-Routes eco-clock-p2` para P2 sin
multipasada. Ambas rutas usan el reloj de llegada y el filtro temprano,
H.264 a 6000 kbps y D3D11 directo en el adaptador 1. Cada grabación local
tuvo 150 s con previa en segundo plano y 150 s con previa oculta, sin
audio ni red. Las 300 muestras de cada una mantuvieron foco y captura
compartida. Se alinearon por QPC los datos de NVIDIA cada 3 s con las
fases de grabación. Sin Streamlet se usaron los segundos 48 a 348 del
muestreo y el codificador permaneció inactivo.

| Medida | Sin Streamlet | P4 | P2 |
| --- | ---: | ---: | ---: |
| RTX en los 9 s previos (°C) | 83,68 | 82,88 | 85,29 |
| Media / máxima (°C) | 85,03 / 87,18 | 87,53 / 88,93 | 87,81 / 89,04 |
| Lecturas por debajo de 85 °C | 55/101 | 1/100 | 0/100 |
| Potencia media de la RTX (W) | 33,12 | 36,89 | 35,36 |
| Uso de RTX / motor de codificación (%) | 90,55 / 0 | 95,96 / 13,95 | 95,87 / 8,82 |
| Últimos 150 s (°C / W) | 84,91 / 31,70 | 87,94 / 35,90 | 87,94 / 34,29 |
| CPU del proceso / RAM (MiB) | — | 0,62 % / 658 | 0,59 % / 599 |
| Entregas WGC por segundo estimadas antes del filtro | — | 86,81 | 85,85 |
| Cuadros decodificados / duración entre PTS (s) | — | 17 950 / 299,317 | 17 962 / 299,383 |
| FPS del MP4 / mínimo por segundo | — | 59,967 / 57 | 59,993 / 59 |
| Segundos completos con al menos 60 cuadros | — | 292/299 | 297/299 |
| Intervalo P99 / máximo del MP4 (ms) | — | 17 / 67 | 17 / 34 |
| Intervalos >25 ms / >50 ms | — | 6 / 2 | 2 / 0 |

Sin descartes de cola ni grabador. No se detectaron pares consecutivos
idénticos al decodificar en gris a 320×180. Todos los intervalos del MP4
superiores a 25 ms coinciden en posición con huecos en la etapa WGC,
incluidos los de 67 ms a 249,050 y 271,700 s con P4. La traza empieza en
la captura y no distingue el renderizado del juego, la entrega de Windows
y el filtro. El contador térmico de software avanzó prácticamente todo
el tiempo en los tres casos. El de hardware no aumentó.

Como control de calidad se recodificaron los primeros 1800 cuadros de cada
MP4 por separado con ambos perfiles. Se comparó la luminancia NV12 por
PTS contra el mismo vídeo decodificado, a 6,18 Mbps efectivos en las cuatro
salidas. P4 y P2 dieron respectivamente 40,13 y 39,78 dB de PSNR-Y sobre
la fuente P2 y 40,41 y 39,75 dB sobre la fuente P4. Esto estima la pérdida
adicional al recodificar. Faltan fotogramas originales sin comprimir para
medir la primera generación.

P2 redujo el uso de NVENC y consumió 1,53 W menos de media que P4.
La temperatura final fue similar y P2 arrancó más caliente. Una pasada
por perfil no permite atribuir los cambios de cadencia al codificador.
Se mantiene P4 por defecto. Al terminar, el archivo de Fortnite indicaba
`bUseDynamicResolution=True` y `sg.ResolutionQuality=100`. Para buscar
margen térmico, comparar la configuración actual con escalas 3D fijas
del 100 % y 85 % manteniendo la salida a 1080p60.
Datos locales en `target/isolate-none-01`, `target/isolate-p4-01`,
`target/isolate-p2-01` y `target/fort-quality/psnr.txt`.

### Vista previa compartida y entregas WGC del 19 de diciembre

En Windows, una sola ventana sin recorte, efectos ni otras capas, encajada
en el lienzo, puede entregar a la interfaz la copia BGRA pequeña que ya
descargó D3D11. La interfaz la centra según las dimensiones originales.
Así se evita subirla al compositor wgpu y descargar el lienzo de nuevo.
La salida directa mantiene NV12 y NVENC en la GPU. Para volver a componer
la vista previa como antes, iniciar el proceso con
`STREAMLET_DIRECT_PREVIEW=0`. La ruta por RAM sigue siendo necesaria
cuando se añade otra capa.

El banco registra `previa_directa` en cada muestra. `FrameArrived antes
del filtro` incluye las entregas que se descartan por tiempo o límite de
FPS. Se registran el intervalo máximo, los conteos sobre 25 y 50 ms y la
espera máxima hasta que el puente recibe la textura aceptada. Con
`--timing-tsv`, los eventos `gap FrameArrived` de `*.timing.events.tsv`
marcan intervalos de más de 25 ms entre entregas, medidos en QPC. Una
pausa aquí puede incluir el origen, Windows o la ejecución del callback.

Comparación local con `motion.exe 190 --fps=90`, ventana de 642×392,
perfil 1080p60, ruta `eco-clock`,
NVENC P4 y vista previa de fondo de 960×540. El patrón solicita 90 FPS.
Windows entregó aproximadamente 66–70 imágenes por segundo en los
bloques observados. Se usó el mismo ejecutable de desarrollo, sin audio
ni red. Cada toma incluyó dos tramos directos de igual duración, primero
con vista previa y luego sin ella. La primera pareja añadió un tercer
tramo con una segunda capa para forzar el respaldo.

| Orden | Previa | Segundos por tramo | CPU del proceso | 3D Radeon del proceso | FPS WGC por PTS | Intervalos WGC >25 ms |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | Compuesta | 10 | 0,48 % | 0,20 % | 59,90 | 2 |
| 2 | Compartida | 10 | 0,43 % | 0,00 % | 57,80 | 43 |
| 3 | Compartida | 15 | 0,45 % | 0,00 % | 57,90 | 62 |
| 4 | Compuesta | 15 | 0,58 % | 0,20 % | 56,35 | 108 |

CPU normalizada por procesadores lógicos y motor 3D medidos durante
la vista previa, excluido el primer segundo. FPS e intervalos medidos
en los dos tramos directos juntos. Los conteos sobre 25 ms coincidieron
en WGC tras el filtro, NV12 y NVENC en cada toma. De los 62 intervalos
largos de la tercera toma, 38 acabaron a menos de 3 ms de una entrega
precedida de un hueco de más de 25 ms en el callback. El filtro también
puede saltar un intervalo de salida aunque la entrega tarde menos.
Al decodificar los MP4 de las tomas 3 y 4 hubo 57,90 y 56,34 cambios
por segundo, sin repeticiones, retrocesos ni contadores ilegibles.
Se redujo el trabajo de la Radeon en ambas comparaciones. La variación
de FPS cambió de signo. Este banco no mide la interfaz completa, el
juego ni el equilibrio térmico. Datos en `target/preview-route-{0,1}-{01,02}`.

En las dos tomas iniciales con `-RamFallback`, el contador Gray dejó de
ser legible en nueve cuadros consecutivos justo al añadir la segunda
capa. El primer fallo apareció a los 19 515 y 19 587 ms, respectivamente.
Mientras se reabre la captura común se reutiliza la última previa BGRA.
Con una ventana pequeña, D3D11 puede pasar la textura sin escalar y
conservar los bytes de relleno al final de cada fila. En esta ventana
se midieron 2688 bytes por fila, frente a 2568 bytes de píxeles. El
puente WGC publica ahora el paso de fila en `GstVideoMeta` cuando hay
relleno. Reutiliza el tamaño medido al envolver la primera textura.
El lector `read_motion` indica la posición y el tiempo de los primeros
contadores ilegibles para poder cruzarlos con el registro.

Con el paso de fila corregido, las dos tomas de `target/preview-route-{1,0}-03`
dieron cero contadores ilegibles, pero en cada una se observó un retroceso
del patrón. Con la vista previa oculta el motor solicita una imagen por
segundo, que puede ser anterior a los últimos paquetes de la ruta directa.
Al pasar a RAM con la ventana aún visible, se detiene la entrega de los
paquetes directos y se pide una última imagen a D3D11. Sólo en ese relevo
se esperan hasta 25 ms. Si no llega, queda disponible la muestra anterior.
El registro `Relevo D3D11 a RAM` indica si llegó una imagen y cuánto tardó.

Verificación final con tres tramos de 7 s por toma y `-RamFallback`.
Los FPS directos se calculan por PTS en WGC antes del relevo. Las
repeticiones y el intervalo máximo corresponden al MP4 completo.

| Medida | Compartida (1-04) | Compuesta (0-04) |
| --- | ---: | ---: |
| 3D Radeon del proceso con previa | 0,00 % | 0,22 % |
| FPS directos | 54,34 | 55,94 |
| Intervalos >25 ms en WGC / NV12 / NVENC | 77 / 77 / 77 | 55 / 55 / 55 |
| Espera de la nueva muestra (ms) | 19,08 | 3,06 |
| Reapertura de captura común (ms) | 152 | 148 |
| Descartes del motor / grabador | 2 / 0 | 2 / 0 |
| Cuadros decodificados / repetidos | 1155 / 212 | 1175 / 212 |
| Retrocesos / ilegibles | 0 / 0 | 0 / 0 |
| Intervalo máximo del MP4 (ms) | 36 | 48 |

La generación de la fuente en RAM avanzó unas 30 veces por segundo
entre las muestras 1 y 7 de ambas tomas. El archivo puede contener
60 cuadros por segundo y sólo 30 imágenes nuevas. Queda por aislar la
cadencia de la captura común y contrastar la ruta directa con una
repetición larga de Fortnite. Los datos están en `target/preview-route-1-04`
y `target/preview-route-0-04`.

### Sincronización de WGC y frecuencia del respaldo en Windows

En el banco local con la ventana de `motion.exe 115 --fps=90` y el perfil
1080p60, la fuente `d3d11screencapturesrc` elegía 30/1 al abrir y al
reabrir la captura. Se confirmó con `GST_DEBUG=basesrc:5`. El máximo de
`videorate` permitía esa elección. Ahora el motor negocia la frecuencia
del perfil en D3D11 antes de la descarga. El registro `Captura común
D3D11` muestra tanto la frecuencia pedida como la acordada.

En la ruta nativa con reloj de llegada, si se filtró alguna textura por
exceso de frecuencia en los últimos 250 ms y el intervalo de entrada es
menor que dos periodos, el filtro admite hasta 1,5 periodos de retraso,
con un máximo de 25 ms a 60 FPS. El margen anterior de 0,75 periodos se
mantiene para las fuentes lentas y después de las pausas. El cambio
asigna una marca de presentación a una textura real en cuanto se recibe.
No espera imágenes futuras. Esto puede aumentar la distancia entre el
PTS y el instante de llegada. Conviene comprobar la sincronización con
audio antes de cambiar el modo predeterminado.

Con `--timing-tsv` se calculan dos series a partir de las mismas entregas,
antes de entrar en la cola. `WGC-ref` simula el filtro anterior y
`WGC-filter` indica las texturas aceptadas por el nuevo. Ambas usan el QPC
del callback y PTS relativos a la primera entrega. Sólo se codifica la
segunda serie. Comparar los intervalos dentro de cada serie, ya que el
origen del PTS cambia en el pipeline y al escribir el MP4.

En `target/cadence-after-01`, con NVENC P4, la prueba duró 12 s con
previa, 12 s con previa oculta y 12 s con una segunda capa. El filtro
anterior habría aceptado 1382 texturas a 58,73 FPS con 30 intervalos
superiores a 25 ms. El nuevo aceptó 1411 a 59,96 FPS con un intervalo
superior a 25 ms. El P99 de los intervalos entre entregas aceptadas siguió
en 34,62 ms aunque el P99 de presentación fue de 17 ms.

El respaldo negoció 60/1. Entre las muestras 1 y 12 avanzó 529 veces
en 11 s (48,09 actualizaciones/s), frente a 150 veces en 5 s en
`target/cadence-before-01`. El perfil de salida por sí solo no garantiza
60 imágenes nuevas por segundo. Para separar los tramos de un MP4 sin
descartes del grabador, usar `read_motion.exe archivo.mp4 --ram-frame=N`.
N es el índice desde cero de la primera imagen de RAM, verificado con
la secuencia de cuadros clave del MP4 y el número de paquetes directos.

| Contador Gray en el MP4 | Antes, N=628 | Después, N=1409 |
| --- | ---: | ---: |
| Cambios/s en la ruta directa | 54,29 | 60,00 |
| Repeticiones en la ruta directa | 0/628 | 0/1409 |
| Cambios/s con el respaldo | 29,50 | 45,94 |
| Repeticiones con el respaldo | 181/357 | 168/718 |

Las tomas tienen duraciones distintas y la primera activó el diagnóstico
de negociación de GStreamer. La comparación de filtros con las mismas
entregas es más representativa de su efecto que la diferencia entre tomas.
Los dos archivos pasaron la comprobación de legibilidad y orden del contador.
En la segunda toma se registraron dos descartes del motor durante el
relevo y cero del grabador. Falta separar la frecuencia que entrega la
fuente de las pérdidas al descargar y componer por RAM.

#### Cinco minutos con Fortnite, NVENC P4 y reloj de llegada

El 19 de diciembre se reanudó la repetición desde 04:41, cámara Partida
a 1×. El archivo de ajustes indicaba límite de 120 FPS y resolución dinámica.
Se conservaron los ajustes del juego. Sin PresentMon no se conocen sus
FPS presentados. Se ejecutó `streamlet-cadence.exe` con
`bench-windows-wgc.ps1 -Routes eco-clock -Seconds 6 -RecordSeconds 150 -Profile 1080p60`,
capturando sólo la ventana del juego en un MP4 local sin audio ni red.
Datos y traza en `target/cadence-fort-01/1-eco-clock`.

| Medida | Resultado |
| --- | ---: |
| Cuadros decodificados / duración entre PTS | 17 952 / 299,200 s |
| FPS del archivo / mínimo en un segundo completo | 59,997 / 59 |
| Segundos completos con al menos 60 imágenes | 298/299 |
| Intervalo de presentación P99 / máximo | 17 / 34 ms |
| Intervalo P99 de llegada al grabador | 29,47 ms |
| Intervalos >25 ms, filtro anterior simulado / nuevo | 4 / 1 |
| Descartes de motor / grabador | 0 / 0 |
| CPU normalizada / RAM de Streamlet | 0,62 % / 637 MiB |
| Utilización media de la RTX / codificador | 89,63 % / 13,80 % |
| Potencia media de la RTX | 42,25 W |
| Temperatura media / máxima de la RTX | 86,58 / 88 °C |

El reloj de la prueba incluye el arranque y la tasa media de paquetes
en las 300 muestras fue 59,84/s. La tasa del MP4 usa el intervalo entre
el primer y el último cuadro. No hubo pares consecutivos idénticos al
comparar luminancia decodificada a 320×180. La comparación es sensible a
pequeñas diferencias de compresión. De los ocho intervalos de entrega
superiores a 25 ms antes del filtro, el de 33,546 ms coincide en QPC
con el único salto de PTS del MP4 a 49,717 s. También se observa en WGC,
NV12 y NVENC. El callback por sí solo no identifica la causa en el juego
o en Windows. El retraso máximo de llegada respecto al PTS relativo del
filtro pasó de 12,6 a 19,3 ms en esta traza.

Fortnite conservó el foco y la captura se mantuvo compartida en las 300
muestras. La RTX indicó limitación térmica en todas ellas. Excluidos los
primeros dos segundos de cada fase, la media fue 86,47 °C con previa y
86,70 °C sin ella. Son tramos consecutivos con contenido diferente. Queda
pendiente la meta de menos de 85 °C. Para probar la misma ruta en la
copia local, abrir `dist/thermal-test/Streamlet/Probar-Cadencia-60.cmd`.
El lanzador activa las opciones sólo en ese proceso.

### Coste de NVENC a igualdad de imágenes

El 19 de diciembre de 2026 se separaron dos opciones que habían variado
a la vez en la prueba P4/P2. El [manual de NVIDIA](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.0/nvenc-video-encoder-api-prog-guide/index.html)
describe el compromiso entre velocidad y calidad de los perfiles y el
coste de analizar cada imagen en dos pasadas. En
[nvd3d11h264enc](https://gstreamer.freedesktop.org/documentation/nvcodec/nvd3d11h264enc.html)
`multi-pass=default` delega la elección. Esa etiqueta por sí sola no
demuestra que hubiera dos pasadas en este equipo.

Se leyó el MP4 de `target/cadence-fort-01`. El banco decodifica H.264 en
CPU, sube NV12 a D3D11 y recodifica en la RTX 4060 Laptop con 6000 kbps
CBR, GOP de 120, baja latencia y sin B-frames. Sólo lee vídeo, sin red.
La prueba de calidad compara los primeros 1800 cuadros por PTS con la
luminancia del MP4 decodificado. Estima pérdida por recodificación.
El archivo de referencia ya había pasado por NVENC.

| Perfil | Multipasada | kbps efectivos | PSNR-Y (dB) | Diferencia con P4 (dB) |
| --- | --- | ---: | ---: | ---: |
| P4 | Predeterminada | 6172,61 | 39,8159 | 0 |
| P4 | Desactivada | 6172,61 | 39,8159 | 0 |
| P3 | Desactivada | 6171,04 | 39,6523 | −0,1636 |
| P2 | Desactivada | 6174,44 | 39,1095 | −0,7064 |

Para reproducir, usar PowerShell con el runtime de GStreamer en PATH,
el MP4 local en `$video` y el índice de la RTX en D3D11 en `$adapter`
(1 en este equipo). Usar un directorio nuevo por corrida. Cerrar las
aplicaciones de emisión antes de compilar y medir.

```powershell
cargo build --offline --locked --manifest-path scripts/bench-wgc/Cargo.toml --target-dir target/bench-wgc --bin nvenc_probe --config 'profile.dev.package.streamlet-bench-wgc.opt-level=3'
.\target\bench-wgc\debug\nvenc_probe.exe $video $adapter quality
.\scripts\bench-windows-nvenc.ps1 -Video $video -Adapter $adapter -OutDir target/nvenc-run
.\scripts\bench-windows-nvenc.ps1 -AnalyzeOnly -OutDir target/nvenc-run
```

El modo de potencia entrega los mismos 1080 cuadros a ritmo de reproducción
por tramo. Alterna un control, cuatro variantes, otro control, las variantes
en orden inverso y un control final. Los controles mantienen la decodificación
y la subida a D3D11 sin NVENC. Se excluyen los primeros cuatro segundos y
el último de cada tramo para reducir los efectos del arranque y la salida.
Las lecturas de [NVIDIA SMI](https://docs.nvidia.com/deploy/nvidia-smi/index.html)
son de toda la RTX y se alinean con los tramos por hora del equipo.
Las diferencias respecto al control estiman el coste adicional en esa carga.
No incluyen la captura WGC, la mezcla de escenas ni la red.

**RTX 4060 Laptop con Fortnite pausado en primer plano.** Antes del
banco, con Streamlet cerrado y sin codificación, cinco lecturas indicaron
86,23–86,41 °C y 88–90 % de carga. Durante el banco el reloj gráfico fue
1620 MHz en las muestras analizadas y la limitación térmica de software
estuvo activa en todas. Cada fila da el mismo peso a cada tramo del
perfil. Los tres controles promediaron 34,34 W. Datos en
`target/nvenc-power-01` y `target/nvenc-quality-01.txt`.

| Perfil | W primera vuelta | W vuelta inversa | Media (W) | Media de las medianas (W) | NVENC (%) |
| --- | ---: | ---: | ---: | ---: | ---: |
| P4 predeterminado | 38,10 | 36,97 | 37,54 | 37,87 | 14,18 |
| P4 una pasada | 38,02 | 36,80 | 37,41 | 38,33 | 14,46 |
| P3 una pasada | 38,23 | 37,59 | 37,91 | 38,32 | 11,37 |
| P2 una pasada | 38,18 | 37,07 | 37,62 | 37,86 | 8,69 |

En estas condiciones, añadir P4 predeterminado al control coincidió con
unos 3,19 W más en la tarjeta. Hubo más diferencia entre las dos vueltas
del mismo perfil que entre las medias de los perfiles. P2 redujo la
ocupación del codificador y perdió calidad, sin ahorro reproducible de
potencia. P4 con una pasada explícita tampoco dio un ahorro consistente.

**Segunda corrida con menos carga.** Se dejó Fortnite pausado en segundo
plano y el patrón de 640×360 a 24 FPS en primer plano. El vídeo que se
recodificó fue el mismo MP4 de Fortnite. La carga de la tarjeta en los
controles bajó del 89,36 % al 36,59 %. Hubo limitación térmica en 3 de
142 lecturas analizadas, frente a 140 de 140 en la primera corrida.
La temperatura media de los controles pasó de 78,23 a 71,41 °C entre
el primero y el último. Datos en `target/nvenc-power-02`.

| Perfil | W primera vuelta | W vuelta inversa | Media (W) | Media de las medianas (W) | NVENC (%) |
| --- | ---: | ---: | ---: | ---: | ---: |
| P4 predeterminado | 17,55 | 16,63 | 17,09 | 16,88 | 20,50 |
| P4 una pasada | 17,36 | 16,79 | 17,08 | 16,70 | 21,58 |
| P3 una pasada | 16,71 | 15,71 | 16,21 | 16,68 | 16,65 |
| P2 una pasada | 16,82 | 16,74 | 16,78 | 16,67 | 12,38 |

Los controles promediaron 16,77 W. La media de P3 fue inferior al control,
algo que no se reprodujo con el juego en primer plano. El reloj, el
consumo del juego y la temperatura variaron durante la medición. El
resultado no permite asignar una potencia fija a NVENC. Las 22 fases
completaron 1080 cuadros cada una, en el margen de 60 ± 0,5 FPS. El banco
comprueba la cadencia media de salida y no mide los FPS de Fortnite.

**Decisión.** Conservar P4. [NVENC tiene hardware dedicado](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.0/nvenc-application-note/index.html)
y el porcentaje de uso de ese motor no representa el consumo de toda la
RTX. En este portátil conviene medir el margen del renderizado del juego
antes de sacrificar calidad de compresión. La siguiente comparación térmica
sería repetir con el juego en primer plano y escalas de renderizado fijas,
misma escena y salida 1080p60, alternando el orden a temperatura inicial
comparable. Ninguna de estas mediciones cambia los ajustes del juego.

### Presión térmica y entregas de Windows Graphics Capture

En Windows, tres muestras seguidas con ocupación 3D de al menos el 95 %,
temperatura de al menos 83 °C o limitación térmica declarada por el
controlador activan el ahorro. Para salir se necesitan diez lecturas sin
limitación, con las medidas disponibles por debajo de 85 % y 80 °C.
La falta de sensor no cuenta como calor. El umbral de 83 °C es una decisión
de la aplicación para este ensayo, independiente del límite del fabricante.
Con la vista en segundo plano y la captura compartida se solicita una
descarga por segundo bajo presión. En primer plano se conserva la previa
normal. `STREAMLET_GPU_ECO=1` fuerza también el ahorro en frío y `0`
desactiva ese presupuesto adicional. No se cambian los FPS del programa,
el bitrate ni la configuración de la GPU.

La prueba de captura requiere la ruta nativa con reloj de llegada a 60 FPS.
Usar `scripts/bench-windows-wgc.ps1` con `-Routes eco-clock -Profile 1080p60
-Seconds 6 -RecordSeconds 30 -AdaptiveWgc` y un directorio nuevo. Omitir
`-AdaptiveWgc` para el control. El modo experimental
(`STREAMLET_ADAPTIVE_WGC=1`) exige tres segundos de presión con al menos
84 entregas/s, al menos 58 salidas/s y sin huecos del filtro. Entonces
solicita 4 ms en MinUpdateInterval y comprueba la lectura de vuelta.
Ante un salto del PTS de más de 25 ms se vuelve a cero en el puente.
También se revisan cada segundo la presión y las tasas de entrada y
salida. Si hay una pérdida o se baja de 66 entradas/s o 58 salidas/s
no se vuelve a limitar esa sesión. Comprobar en el registro `WGC adaptativa`
si se activó realmente.

**Fortnite, 19 de diciembre de 2026.** Repetición de 14:45 a velocidad
normal, buscando 04:41 antes de cada ejecución del banco. El tiempo de
carga y de arranque varía entre ejecuciones. Son tramos comparables, sin
alineación exacta por fotograma. DirectX 12 a 1920×1200 con límite de
120 FPS y sincronización vertical desactivada. La interfaz del juego
mostró DLSS Calidad con mínimo del 66 % y resolución dinámica activa,
aunque el archivo guardaba `sg.ResolutionQuality=100`. Se usó TAA y
resolución dinámica desactivada para las tres escalas fijas. Se restauró
el ajuste original para el último control. Salida local de vídeo con
NVENC P4 a 1920×1080, 30 s con previa en segundo plano y 30 s oculta.
Los FPS corresponden a las marcas de tiempo del vídeo. No se midieron
los FPS presentados por el juego ni el rendimiento de red.

En el piloto con DLSS y 8 ms, WGC pasó de 91,1 a 60,3 entregas/s y hubo
dos saltos en el segundo de prueba. Al 90 % con TAA, el prototipo de
4 ms se activó a las 20:54:31,071 y volvió a cero a las 20:54:32,956
al detectar el único salto (33 ms). La segunda toma al 90 % se hizo a
0 ms. Al 100 % no se cumplieron las condiciones para limitar la fuente.
Se mantuvo el intervalo a cero también al 85 % y en el control final.

Resultados con intervalo efectivo de 0 ms. La potencia y la temperatura
corresponden a toda la RTX. Cada fila resume 60 muestras de un segundo
con Fortnite en primer plano y captura compartida. En las cuatro tomas
los contadores de descartes del motor y del grabador quedaron a cero.

| Renderizado de Fortnite | FPS del MP4 | Intervalos >25 ms | Máximo | W medios | °C medios | °C máx. |
|---|---:|---:|---:|---:|---:|---:|
| TAA 100 % | 59,933 | 4 | 34 ms | 38,02 | 88,37 | 89 |
| TAA 90 % (segunda toma) | 60,001 | 0 | 17 ms | 36,60 | 88,37 | 89 |
| TAA 85 % | 60,000 | 0 | 17 ms | 35,32 | 88,15 | 89 |
| DLSS Calidad, dinámica | 60,000 | 0 | 17 ms | 34,19 | 88,13 | 89 |

El control con DLSS registró 3565 cuadros en 59,4 s. Al decodificar
el MP4 y comparar la luminancia a 320×180 no hubo pares consecutivos
idénticos. En 331 comparaciones la diferencia absoluta media fue menor
de 0,5. La compresión y las partes estáticas impiden deducir de ello
cuántas imágenes distintas presentó el juego. Streamlet promedió
639 MiB de RAM y 0,56 % de CPU normalizada al total del equipo.
Al volver a DLSS Calidad, el menú mostró otra vez el mínimo de 66 %
y el juego guardó `sg.ResolutionQuality=67`. No se editó el archivo.

El controlador señaló limitación térmica en las 60 muestras de cada
toma y ya marcaba 89 °C antes de abrir la fuente en el control final.
DLSS tuvo la menor potencia observada. La comparación con TAA cambia
también el método de reconstrucción y la resolución dinámica. Estas
tomas cortas sobre una GPU ya caliente no aíslan el coste de Streamlet
ni permiten afirmar una reducción sostenida de temperatura.

Para aislar la entrega de WGC se usó `streamlet-bench-wgc.exe` sin
codificar, con 300 intervalos por toma tras calentar y orden de prueba
0, 4, 8, 8, 4, 0 ms. Bajo DLSS, los dos controles de 0 ms recibieron
97,50–100,86 entregas/s con percentil 99 de 16,87–16,92 ms. A 4 ms
se recibieron 69,14–74,17 entregas/s con percentil 99 de 25,56–26,50 ms.
A 8 ms fueron 61,09–61,69 entregas/s y 28,50–28,90 ms. Se conserva
0 ms por defecto y el filtro de cuadros sobrantes en el callback.
Desde 0.8.8, una ventana apta para la ruta directa con NVENC y salida de
60 FPS usa WGC nativa con reloj de llegada de forma predeterminada. Si
falla, se prueba la captura D3D11 de GStreamer y el motor puede pasar a
RAM. `STREAMLET_NATIVE_WGC=0` permite empezar con la captura de GStreamer.
Para evaluar el objetivo de menos de 85 °C conviene repetir con DLSS
y distintos límites de FPS del juego, alternando el orden, con y sin
captura y con tiempo suficiente para estabilizar la temperatura.

### DLSS Calidad con límites del juego

La comparación mantuvo DirectX 12, resolución de ventana 1920×1200,
DLSS Calidad con resolución dinámica y NVENC H.264 P4 a 1080p60. Cada
pasada se preparó en 04:41 de la misma repetición, en tercera persona a
velocidad normal. Los controles tienen 60 lecturas de `nvidia-smi`
aproximadamente cada dos segundos. Las grabaciones tienen 120 lecturas
del motor, una por segundo. Las diferencias de arranque entre el control
y el grabador desplazan el tramo unos segundos. La ganancia térmica se
evalúa por separado de la cadencia del MP4.

Con sombras altas, el control sin captura pasó de 88,60 °C y 35,94 W
a 120 FPS a 81,24 °C y 21,94 W a 60 FPS. En la grabación a 60 FPS la RTX
subió de frecuencia y el consumo medio superó al de la grabación con
límite de 120 FPS. Los 44 intervalos de más de 25 ms a 60 FPS ya estaban
presentes después del filtro de WGC y se conservaron hasta el MP4.

| Ajuste de Fortnite al grabar | FPS del MP4 | Intervalos >25 ms | W medios | °C medios | °C últimos 30 s | °C máx. |
|---|---:|---:|---:|---:|---:|---:|
| 120 FPS, sombras altas | 60,000 | 0 | 33,91 | 88,21 | 88,33 | 89 |
| 60 FPS, sombras altas | 59,615 | 44 | 40,20 | 86,67 | 86,97 | 88 |
| 60 FPS, sombras medias | 59,523 | 57 | 39,68 | 86,53 | 86,73 | 88 |
| 60 FPS, sombras y reflejos desactivados | 59,891 | 12 | 42,04 | 86,19 | 86,27 | 88 |

Las cuatro tomas mantuvieron el foco de Fortnite y la captura compartida.
No hubo descartes en las colas del motor o el grabador. La mejor
temperatura media durante la grabación bajó 2,02 °C y quedó por encima
de 85 °C. El ajuste original de 120 FPS produjo la mejor cadencia y
se restauró junto con las sombras altas y los reflejos en espacio de
pantalla. La prueba anterior a 90 FPS sigue como referencia. El menú de
Fortnite no ofrece 90 FPS y en esta ronda se usaron sus opciones visibles.
Las tomas fueron locales. No se midieron la cadencia presentada por el
juego, el comportamiento al emitir ni efectos de sesiones más largas.
Los datos están en `target/thermal-dlss-*-control.csv` y
`target/thermal-dlss-*-record`.

### Validación de red del 19 de diciembre

El banco de Windows admite un receptor Rust en el ejecutable de pruebas.
Escucha una publicación en 127.0.0.1:1936, cuenta los mensajes H.264 y AAC
y comprueba el orden de las marcas de tiempo del vídeo. No requiere WSL.
Usar el ejecutable que figura en la salida de `cargo test --bin midulive --no-run`
como `$receptor`. Cerrar Streamlet y usar el mismo MP4 con movimiento en
ambas pasadas. La escena del banco reproduce el archivo en bucle.

```powershell
rustc --edition=2024 -O scripts/bench-windows-proxy.rs -o target/bench-windows-proxy.exe
.\scripts\bench-windows-network.ps1 -Video $video -Receiver $receptor -Executable $anterior
.\scripts\bench-windows-network.ps1 -Video $video -Receiver $receptor -Executable $nuevo
```

Una pasada por ejecutable con la grabación de Fortnite a 1080p como fuente,
salida 720p30 a 2800 kbps y bitrate dinámico. El proxy limitó la lectura
a 6 Mbps, luego 2 Mbps entre los segundos 30 y 60, finalmente 6 Mbps.

| Medida | Anterior | Nuevo |
| --- | ---: | ---: |
| Cuadros H.264 recibidos / codificados | 3027 / 3027 | 3026 / 3026 |
| Intervalo máximo de vídeo en el receptor | 34 ms | 34 ms |
| Objetivo mínimo de vídeo | 1370 kbps | 1469 kbps |
| Ocupación máxima de cola en el muestreo periódico | 46,9 % | 49,7 % |
| Tiempo hasta 2520 kbps tras retirar el límite | 7,07 s | 2,35 s |
| Objetivo al finalizar | 2520 kbps | 2520 kbps |

Ambas pasadas terminaron sin desbordamientos ni retrocesos de tiempo.
La segunda recuperó antes el 90 % del objetivo, con un pico de cola mayor.
Son observaciones de una pareja de ejecuciones. No aíslan la variación de
Windows, el orden de las pruebas ni la diferencia de compilación.

El siguiente ajuste (`recovery-test`) permite sondear el 95 % del objetivo
tras al menos 15 s en el 90 % si el primer recorte fue desde el objetivo.
Exige un solo destino, cola de hasta el 5 %, sin pérdidas ni recaídas,
con avance de bytes y un caudal medio de vídeo de al menos el 90 % del
bitrate actual. Cambiar de destino o una pausa del equipo reinicia la
medición. Si se mantiene la calma, se puede volver al 100 % tras otros
5 s. Si no se cumplen los criterios se conserva la espera habitual de 60 s.
El objetivo del codificador y el caudal instantáneo de la red son medidas
distintas.

En una pasada de 100 s con el mismo MP4 y los mismos límites, el objetivo
de `recovery-test` bajó a 1442 kbps. Al restablecer los 6 Mbps, tardó
4,42 s en volver a 2520 kbps, 19,89 s en llegar a 2660 y 24,96 s en
recuperar 2800. El receptor local obtuvo los 3026 cuadros codificados,
con un intervalo máximo entre marcas de 34 ms y ningún retroceso. El pico
de cola muestreado fue del 55,6 %. Frente a `network-test`, la vuelta al
90 % fue más lenta y el pico de cola mayor en esta pasada. La novedad es
que se completó la subida al 100 % dentro de la ventana de prueba.
Falta repetir con una conexión real y con congestión recurrente.

En una prueba de 75 s a Twitch con `--selftest --twitch-test`, una señal
sintética a 720p30 y 2800 kbps, el objetivo bajó a 1106 y se recuperó hasta
2520 kbps. Hubo cinco escrituras de al menos 250 ms en una ventana de 10 s,
con máximo de 600 ms y hasta 162 paquetes pendientes de 320. El resumen TCP
indicó 0,25 % de bytes retransmitidos y RTT final de 116 ms. Streamlet no
registró descartes ni reconexiones. El modo de prueba de [Twitch Inspector](https://inspector.twitch.tv/)
no mide la experiencia del espectador.

La segunda pasada a Twitch repitió los 75 s con el mismo patrón de ruido
generado localmente, sin micrófono y con `MIDULIVE_TCP_TRACE=1`. El objetivo
mínimo fue 921 kbps y el final 1201 kbps. No hubo descartes ni reconexiones.
El resumen indicó un 0,42 % de bytes retransmitidos, RTT final de 110 ms y
cero esperas agotadas. En las cuatro bajadas, la muestra TCP inmediatamente
anterior (entre 0,26 y 0,84 s antes) tenía en vuelo al menos el 97 % de la
ventana de congestión. El contador acumulado de tiempo limitado por la
ventana de recepción se mantuvo en cero. El de congestión llegó a 54,5 s.
Esto concuerda con limitaciones de transporte, sin localizar las pérdidas.
Dos pasadas cortas no justifican fijar la capacidad de subida ni cambiar
parámetros globales de Windows. Las pruebas se cerraron al final de cada toma.

## Ruta común y respaldo por RAM

1. `crates/platform/src/windows/screencast.rs`: Windows Graphics Capture
   entrega cuadros D3D11. El límite de FPS descarta los sobrantes antes de
   que `d3d11download` pase los restantes a memoria del sistema. Una fuente
   oculta deja pasar hasta un cuadro por segundo antes de la descarga.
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

### Ruta directa de una ventana

Windows intenta WGC → D3D11 → NVENC H.264 para una única ventana sin recorte
ni efectos que ocupe el lienzo principal. La ruta comprueba las texturas
`D3D11Memory` y que la captura y el codificador están en el mismo adaptador.
El audio, la salida MP4 y los destinos RTMP siguen usando el motor común.
La captura comparte la textura BGRA mediante `tee`. Una rama la convierte
a NV12 en D3D11 para NVENC. La otra limita los cuadros antes de entrar a
una cola de una imagen. Un segundo `d3d11convert` limita la textura a 960×540
antes de `d3d11download`. El compositor recibe el tamaño original para
encuadrar y recortar. La vista previa todavía usa RAM y wgpu.
Con el modo juego en segundo plano solicita hasta 15 imágenes/s
y, oculta, aproximadamente una por segundo para mantener el respaldo.
La captura común se cierra en otro hilo al confirmar el primer paquete
y la primera imagen de la rama compartida. Durante el relevo pueden
coincidir ambas capturas. Si la vista previa se atasca durante cuatro
segundos se reabre la captura común sin interrumpir un NVENC que siga
entregando paquetes. Las escenas con capas, transiciones o varios encoders usan el
compositor común. Si la ruta directa deja de ser compatible, da un error o
deja de entregar vídeo, la sesión vuelve a la ruta por RAM con un keyframe
y la conserva hasta que se abre otro codificador.

### Cambios del 19-12-2026 pendientes de validar en Windows

- La salida directa admite reducciones proporcionales del lienzo, incluido
  el redondeo de 1920×1080 a 854×480. WGC recibe los FPS del codificador.
  La conversión principal añade bandas para encajar una ventana 16:10.
  Antes del primer paquete se verifican formato NV12, tamaño, memoria D3D11
  y adaptador de NVENC. Enhanced Broadcasting sigue en la ruta común.
- El monitor de Windows consulta PDH cada segundo. Si hay una única NVIDIA
  identificable y activa, intenta leer temperatura, frecuencia y
  [señales térmicas de NVML](https://docs.nvidia.com/deploy/nvml-api/latest/api/group__nvmlClocksEventReasons.html)
  con la DLL del sistema. Una lectura ausente no confirma que la GPU esté fría.
  Tras tres muestras con limitación térmica o uso 3D ≥95 %, la vista previa
  de juego en segundo plano pasa a 5 FPS. Vuelve a su límite habitual tras
  diez muestras sin presión y con uso inferior al 85 % cuando está disponible.
  Estos umbrales son provisionales. La política sólo afecta a la vista previa.
- Al ocultar o parar se liberan los pools de salida inactivos. Al quedar
  inactivo un lienzo se sueltan también las referencias a las texturas subidas.
  En el registro, comparar memoria privada y residente por separado. Las líneas
  `Recursos Windows` expresan CPU relativa a los procesadores disponibles.
  `Niveles Windows` reutiliza una lectura de los vúmetros cada diez segundos.
  Los picos de un instante no describen el audio de todo el intervalo.
- En Ajustes → Salida se distinguen la prueba de subida, el presupuesto,
  el caudal observado sin congestión y la estimación con colas llenas.
  Las dos últimas cifras corresponden al conjunto de destinos activos.
  Los avisos de cola sostenida identifican el destino individual por ID.
  Se conservan hasta 16 combinaciones. La prueba manual renueva los presupuestos.
  Tras 240 muestras consecutivas tranquilas, se permite aumentar el presupuesto
  anterior si el cambio alcanza el 3 %. Con congestión sigue rigiendo el 10 %
  y el límite de caída a la mitad por sesión. El presupuesto tentativo de
  1827 kbps para 1218 kbps transportados no acredita 1827 kbps de capacidad.
  Una nueva resolución en directo requiere aceptar la reconexión.

### Comparación reproducible a 480p30

Sólo fuera del directo. Pasar el HWND decimal del juego al diagnóstico
`--selftest --window-phases --window HWND --secs 25 --scaled-480p --system-audio --timing-tsv`.
El perfil usa un lienzo 1080p30, subida simulada de 1744 kbps, H.264 de
1000 kbps y AAC de 160 kbps. No abre conexiones. Hacer tres pasadas por ruta
alternando el orden y manteniendo el mismo tramo, foco, alimentación y tope
de FPS. Para la ruta común definir `STREAMLET_DIRECT_VIDEO=0` sólo en el
proceso de prueba. Para GPU dejarla sin definir. Hacer una pasada adicional
con `--ram-fallback` para comprobar el relevo al añadir una capa.

Verificar con el MP4 la resolución, las bandas laterales, el audio y la
continuidad de las marcas de tiempo. En el TSV, `salida` corresponde al
codificador directo, `RAM` al común y `MP4` al grabador. Comparar P99 y
pausas de más de 50 ms por minuto con PresentMon para el juego por separado.
Descartar como comparación de GPU cualquier pasada sin confirmación de
NV12 en el adaptador de NVENC. Medir también la memoria privada tras parar.

### Mediciones anteriores

En la segunda pasada en vivo de Fortnite, PresentMon contó 0, 7 y 19 cuadros
en pantalla durante más de 33,3 ms en tres intervalos de 20 s, respectivamente
sin captura, con GPU directa y con copia por RAM. Seis de los siete de GPU
aparecieron en los primeros 1,4 s del intervalo analizado, cuando el prototipo
ya llevaba unos 5,4 s iniciado. Los dos picos de CPU más claros en Fortnite
fueron de 44,7 y 32,8 ms. En otros casos subió el tiempo hasta la presentación,
incluido un cuadro que no llegó a pantalla. El CSV describe los cuadros del
juego; falta una traza sincronizada de hilos y colas GPU por proceso para
atribuir los picos a Fortnite, al sistema de presentación o a Streamlet.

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

## Diagnóstico de una ventana por etapas en Windows

La versión anterior con dos capturas pasó de unos 119 a 30 FPS del juego
antes de abrir WGC, incluso con PresentMon solo. El juego seguía a 30 FPS
al cerrar el proceso. Siguen pendientes la causa y la medición del nuevo
código con captura compartida. Los siete tirones del prototipo pertenecen
a otra partida.

Con el juego activo y el paquete de prueba ya compilado, usar PowerShell
desde la carpeta del ejecutable. El modo de diagnóstico fuerza H.264
a 1920×1080 con objetivo de 60 FPS y escribe en `%TEMP%\midulive-selftest`.
Sólo graba localmente. La opción `--system-audio` incluye toda la salida
del sistema y se puede omitir.

```powershell
$game = Get-Process -Name FortniteClient-Win64-Shipping | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
if (!$game) { throw "Falta la ventana de Fortnite" }
.\Streamlet-GPU.exe --selftest --window-phases --window $game.MainWindowHandle --secs 20 --system-audio --ram-fallback --timing-tsv
```

1. Iniciar PresentMon para el PID del juego con `--qpc_time` antes de
   lanzar Streamlet y conservar tramos de referencia al principio y al final.
   Usar una partida con movimiento y mantener el juego en primer plano.
2. Cada fase dura los segundos indicados en `--secs`. Se mide el proceso
   solo, el sondeo de hardware, el motor sin fuentes, la vista previa,
   la grabación con la vista previa activa y luego oculta. Con
   `--ram-fallback` se añade un cuadrado verde para provocar el cambio
   a RAM. Al parar se mide la vista previa restaurada. Con esa opción
   son ocho fases de 20 s más el tiempo de apertura y cierre.
3. Cruzar `FASE` y `MUESTRA` con PresentMon por QPC. Descartar de las
   comparaciones estables los cambios de foco y los primeros segundos
   de cada etapa. La vista previa tarda 1,5 s en contar como oculta.
   La inactividad de Windows es orientativa y puede diferir de la del
   juego. CPU usa 100 % por núcleo lógico. Los porcentajes 3D y de
   codificación corresponden a cada GPU en todo el equipo.
4. Comparar FPS visibles del juego, p99 y cuadros de más de 33,3 ms.
   En el registro de Streamlet, contrastar WGC, NVENC y vista previa
   cada cinco segundos con la salida del motor y los descartes. La
   generación refleja las imágenes publicadas para el compositor.
   Confirmar `compartida=true` durante la grabación directa. Verificar
   por separado la duración, los PTS, el movimiento y el audio del MP4,
   especialmente al aparecer la marca verde. El éxito del comando por sí
   solo no demuestra 60 imágenes distintas por segundo.

### Cómo localizar una pausa y validar las imágenes clave

En la grabación de control anterior, con dos capturas, el compositor
indicaba 60 FPS y el MP4 tenía 1041 muestras en 34,652 s (30,04 FPS).
Al quitar 2 s por extremo, 158 de 919 intervalos del vídeo superaron
50 ms y el p99 fue 67 ms. En el tramo comparable de PresentMon fueron
2 de 924 intervalos visibles del juego y el p99 fue 47,78 ms. Son dos
series diferentes. La diferencia justifica medir cada etapa y no permite
atribuir la causa a una en particular. En tres archivos, los 22 intervalos
entre imágenes clave duraron entre 3,938 y 4,032 s con un objetivo de 2 s.

- Durante una emisión o grabación, la barra muestra la tasa de la primera
  pista codificada. El detalle separa el compositor y los descartes del
  grabador. Los FPS codificados pueden incluir imágenes repetidas.
- En Windows, buscar `Cadencia` en el registro. Las diferencias entre
  marcas de presentación (PTS) miden el espaciado del vídeo. Las de llegada
  miden cuándo trabaja cada hilo. Los percentiles tienen resolución de
  1 ms y el valor 250 agrupa los intervalos de 250 ms o más. El máximo
  se registra sin ese límite.
- Con `--timing-tsv` se guarda un archivo `.timing.tsv` junto al MP4 al
  terminar la prueba. Tiene memoria acotada y la prueba avisa si se
  pierden muestras. Las etapas son captura de Windows (`WGC`), entrada
  del codificador (`NV12`), vídeo comprimido (`NVENC`), tiempo adaptado al
  motor (`salida`) y muestras recibidas por el grabador (`MP4`). Las cuatro
  primeras corresponden a la ruta directa. En RAM sólo continúa `MP4`.
  Usar `1000 × Δqpc / hz` para medir milisegundos y alinear las fases con
  PresentMon. Cada etapa tiene su propia secuencia y los PTS pueden cambiar
  de origen. Comparar intervalos dentro de la misma etapa y ventana de
  tiempo. Emparejar por número de fila tras un descarte daría latencias
  falsas.
- Para cada tramo estable quitar 2 s por extremo, informar el número de
  intervalos, p99 y proporción por encima de 50 ms. Si el primer salto
  aparece en WGC, revisar la entrega de la captura y el ritmo del juego.
  Si aparece entre WGC y NV12, mirar las colas y la conversión. Si sólo
  aparece en `salida`, revisar la conversión de tiempo del motor. Si el
  p99 de llegada sube con PTS regulares, revisar las esperas del hilo.
- Verificar los tiempos finales en las tablas `stts` y `stss` del MP4.
  En la ruta directa se pide una imagen clave según el tiempo del vídeo
  y se comprueba si NVENC la entrega. Con un objetivo de 2 s y entrada
  continua, investigar separaciones mayores de 2 s más un intervalo de
  la fuente y 1 ms de redondeo. Examinar las pausas de la fuente y el
  cambio a RAM por separado. Exigir cero descartes del grabador y
  comprobar la sincronía de audio al inicio, al cambiar de ruta y al final.

Para atribuir una mejora, repetir al menos tres veces con el mismo límite
de FPS y una escena comparable. Alternar el orden de las versiones y
comparar también una ejecución sin TSV para estimar el coste de medir.
La marca verde cambia la escena y sirve para probar la continuidad del
respaldo. Una comparación de rendimiento GPU/RAM requiere la misma escena
en ambas rutas. Queda pendiente medir esta versión en el equipo.

### Cierre de audio de la grabación local

Al detener la grabación, el motor separa el vídeo y conserva la mezcla
hasta que cada pista entrega el último paquete AAC completo que cabe en
el vídeo. La espera se hace en segundo plano y se limita a 350 ms si
falla una pista. Si se inicia enseguida otra grabación o se cierra la
aplicación, se espera al cierre anterior antes de cambiar el reloj o
apagar el mezclador.

Pruebas locales de Windows con NVENC HEVC, vídeo sintético y tono de
440 Hz. Una ejecución por caso y versión, sin Fortnite. Se usó
`--selftest --secs N` y se añadió `--1080p60` para las dos últimas filas.
El indicador es el final del vídeo menos el final del audio según
`tkhd`, en la escala de `mvhd` de 1000 unidades por segundo. Incluye el
inicio diferido de audio. Se comprobó también que `stts` de audio
conserva 1024 muestras por paquete a 48 kHz.

| Duración solicitada | Perfil | Antes | Después | Fin de vídeo | Fin de audio |
| --- | --- | ---: | ---: | ---: | ---: |
| 8 s | 720p30 | 121 ms | 9 ms | 8067 ms | 8058 ms |
| 12 s | 1080p60 | 117 ms | 2 ms | 11999 ms | 11997 ms |
| 60 s | 1080p60 | 111 ms | 1 ms | 60232 ms | 60231 ms |

El criterio de regresión admite 22 ms por el tamaño del bloque AAC y
el redondeo. Esta medición evalúa el cierre del archivo. Para medir la
sincronía percibida durante la partida se necesita un evento audiovisual
común. La prueba `stopping_record_keeps_stream_audio` usa un servidor
RTMP local y verifica la continuidad del directo al terminar el MP4.

## Observaciones que separan etapas

- Prueba sintética de Direct3D11 en el Ryzen 7 7840HS con GStreamer 1.26.9:
  120 cuadros BGRA de 1920×1080 a 120 FPS y una salida limitada a 30 FPS.
  El pipeline anterior descargó 120 y entregó 30. Al limitar los FPS antes
  de descargar, el nuevo descargó 30 y entregó 30. Esto mide transferencias
  de textura en ese caso. Para cuantificar el ahorro de CPU/GPU y latencia
  con un juego hay que repetir con captura real.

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

### Prototipo Direct3D11 en Windows

El ejemplo `bench_d3d11` ejecuta fuera de la app dos capas en un compositor
Direct3D11 a 1920×1080, con NVENC H.264 a 6000 kbps, GOP de 120 cuadros y
sin cuadros B. En las dos variantes el codificador recibe NV12 en memoria
D3D11. En modo `ram` se añade una descarga y una subida de NV12 entre el
compositor y el codificador. Es un control para aislar el coste de ese
viaje por RAM. La ruta de producción usa wgpu y tiene más etapas.

El banco verifica que ambas fuentes, el compositor y NVENC usen el mismo
adaptador DXGI. Comprueba las caps D3D11 a la entrada del codificador y
cuenta los paquetes H.264 que entrega. Mide hasta fin de flujo, con salida
a un sumidero local. No requiere cuentas ni claves.

Con el entorno de GStreamer descrito en [Publicar](PUBLICAR.md#2-paquete-de-windows),
ejecutar en PowerShell:

```powershell
cargo run -p midulive-platform --example bench_d3d11 -- ram --adapter=1 --frames=600
cargo run -p midulive-platform --example bench_d3d11 -- gpu --adapter=1 --frames=600
```

El adaptador 1 fue el de la RTX 4060 en este portátil. El índice puede variar
en otros equipos. Para usar Windows Graphics Capture, añadir a ambos comandos
`--window=HWND` con el identificador decimal de una ventana visible. Mantener
el mismo adaptador, escena y contenido en las dos pasadas.

En tres pasadas sintéticas alternadas por variante, ambas entregaron 600
cuadros H.264 y 2 861 670 bytes por pasada:

| Ruta entre compositor y codificador | Tiempo mediano | Tiempo acumulado de CPU |
| --- | ---: | ---: |
| Descarga a RAM y subida a GPU | 1,564 s | 2,047 s |
| Texturas D3D11 | 1,165 s | 1,016 s |

El test sintético corre tan rápido como puede. Esos tiempos miden el coste
del pipeline al procesar un lote.

También se hicieron tres pasadas por variante con Windows Graphics Capture,
una ventana animada de 960×540 y la misma composición a 1920×1080. Se
contaron 180 cuadros H.264 por pasada:

| Ruta | Tiempo mediano | Tiempo acumulado de CPU |
| --- | ---: | ---: |
| Descarga a RAM y subida a GPU | 3,315 s | 0,797 s |
| Texturas D3D11 | 3,275 s | 0,516 s |

La cadencia quedó alrededor de 55 FPS en ambas. Se midió el trabajo del
proceso del prototipo con una ventana de prueba, sin un juego compitiendo
por la GPU. El intento de enviar la salida WGC a un multiplexor MP4 reveló
paquetes sin PTS. El banco se limita a contar vídeo codificado hasta que se
verifiquen las marcas de tiempo junto con el audio y la grabación.

Al repetir la prueba con contadores de memoria y PTS, la mediana de CPU
bajó de 0,859 s a 0,531 s. El pico de memoria residente del proceso,
incluido el arranque, fue de 168,4 MiB con la copia por RAM y 168,2 MiB
con las texturas en GPU. La cadencia volvió a quedar alrededor de 55 FPS.
En las seis pasadas todos los cuadros llegaron al codificador con PTS y
hubo una unidad H.264 sin PTS después del parser. El problema aparece
con ambas rutas.

La opción `--telemetry=archivo.jsonl` escribe al inicio, aproximadamente
cada segundo y al terminar. Cada lectura incluye modo, PID del banco, tiempo
transcurrido, CPU, memoria residente, cuadros y bytes codificados, y el
contador de PTS ausentes después del parser. Se puede observar con
`Get-Content -LiteralPath archivo.jsonl -Wait`. En el paquete de prueba
optimizado, todos los cuadros de la ventana tuvieron PTS a la salida del
codificador y se observó una unidad sin PTS después de `h264parse` en cada
ruta. Este diagnóstico pertenece al prototipo y no publica datos por red.

Para un equipo modesto, comparar la misma repetición del juego solo, con
grabación local y con salida RTMP local. Observar los peores tiempos por
cuadro del juego (p95/p99), CPU y RAM de Streamlet, motores de gráficos
y codificación por adaptador y cuadros descartados en cada etapa. Después
medir la edad de la cola y los descartes por destino con una ingesta real.
La memoria residente es RAM del proceso. Medir la VRAM por separado.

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

## Qué medir antes de cambiar la emisión

1. **Captura y composición.** Grabar una repetición local de Fortnite con la
   misma escena, resolución, FPS y códec. El diagnóstico de vídeo registra
   cada 10 s las entregas de captura de ventana, los cuadros codificados,
   los retrasos de composición y los descartes del codificador. Una entrega
   puede contener contenido repetido. Para medir imágenes distintas, usar
   movimiento reproducible y analizar la grabación. A 60 FPS el presupuesto
   de un cuadro es 16,7 ms.
2. **Salida.** Repetir con un receptor RTMP local y luego con cada ingesta por
   separado. Con `MIDULIVE_TCP_TRACE=1`, comparar edad y llenado de la cola,
   tiempo de escritura, RTT y retransmisiones por destino. La medición del
   asistente usa Cloudflare para el caudal y, si se eligió un destino con
   servidor, sondea la latencia hasta allí. Para estimar dos destinos en
   simultáneo se necesita medir ambos a la vez. Las emisiones de prueba hacia
   plataformas se hacen con autorización y un modo que no publique el vídeo
   cuando esté disponible.
3. **Prototipo de GPU.** Comparar la ruta actual con captura y composición
   D3D11 en el mismo adaptador que codifica, pasando las superficies al
   codificador como `D3D11Memory`. Medir las copias entre Radeon y RTX si el
   juego y el codificador quedan en adaptadores distintos. La vista previa
   puede tener su propia ruta. Comparar p95/p99 de tiempos por etapa y los
   FPS del juego en pasadas alternadas antes de adoptar esa arquitectura.

Para una salida horizontal compatible con Twitch y Kick, partir de H.264
por hardware, control CBR, fotogramas clave cada dos segundos y audio AAC
estéreo. Twitch recomienda 6000 kbps para 1080p60 y Kick publica un máximo de
8000 kbps. El bitrate elegido debe caber en la subida sostenida, con margen
para el audio y el transporte. Dos conexiones de 6000 kbps de vídeo y 160
kbps de audio requieren 12,32 Mbps antes de contabilizar el transporte.
Reutilizar el codificado ahorra GPU. Un relay remoto reduce la subida del
equipo a una copia y añade un salto y un punto de fallo. YouTube admite
además HEVC y AV1, y Twitch Enhanced Broadcasting puede requerir varias
calidades. Presupuestar por separado esas salidas cuando se habiliten.

[Guía de Twitch](https://help.twitch.tv/s/article/broadcasting-guidelines?language=en_US) ·
[Requisitos de Kick](https://help.kick.com/en/articles/14994318-obs-or-streamlabs-not-connecting-to-kick) ·
[Ajustes de YouTube](https://support.google.com/youtube/answer/2853702) ·
[Twitch Enhanced Broadcasting](https://help.twitch.tv/s/article/enhanced-broadcasting?language=en_US).

Referencias: [Windows Graphics Capture](https://learn.microsoft.com/en-us/windows/uwp/audio-video-camera/screen-capture),
[GStreamer d3d11screencapturesrc](https://gstreamer.freedesktop.org/documentation/d3d11/d3d11screencapturesrc.html),
[GStreamer nvd3d11h264enc](https://gstreamer.freedesktop.org/documentation/nvcodec/nvd3d11h264enc.html),
[guía NVENC](https://docs.nvidia.com/video-technologies/video-codec-sdk/13.0/nvenc-video-encoder-api-prog-guide/),
[períodos de audio WASAPI](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/low-latency-audio).
