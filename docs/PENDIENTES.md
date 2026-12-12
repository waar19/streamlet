# Pendientes de Streamlet 0.5.0

Lo que falta para dar el producto por terminado, en orden de prioridad.
Estado al 12 de diciembre de 2026. **Nada de 0.5.0 está en commit todavía**
(rama `linux-port-phase0`, último commit b84c934).

## 1. Cuentas sin crear apps (lo hace quien publica Streamlet)

Objetivo: quien instale Streamlet sólo pulsa «Conectar». Diseño en
`docs/superpowers/specs/2026-12-12-conectar-cuentas-sin-apps-design.md`.

### Kick
- [x] Servidor de canje desplegado en `https://streamlet-kick.brk718.com/token`
  (Cloudflare Worker `streamlet-kick-token`, cuenta brk718, código en
  `server/kick-token/`). Responde 503 «server not configured» hasta tener
  los secretos.
- [ ] Crear la app «Streamlet» en kick.com → Ajustes → Desarrollador:
  - Dirección de vuelta: `http://localhost:51847/callback`
  - Permisos: `user:read channel:read channel:write chat:write`
- [ ] Poner sus secretos en el servidor (cada comando pide el valor; se
  escribe en la terminal, nunca en el chat ni en un archivo del repo):
  ```bash
  cd server/kick-token
  npx wrangler secret put KICK_CLIENT_ID
  npx wrangler secret put KICK_CLIENT_SECRET
  ```
- [ ] Rellenar `MIDULIVE_KICK_CLIENT_ID` en `.env.local` (la dirección del
  servidor ya está puesta).
- [ ] Probar el inicio de sesión real: conectar, escribir en el chat,
  cambiar título y categoría, desconectar. Nunca se ha probado contra Kick
  de verdad (ni con app propia ni a través del servidor).
- Para cambiar el secreto más adelante: se cambia en Kick y se repite
  `npx wrangler secret put KICK_CLIENT_SECRET`. No hace falta otra build.

### Twitch
- [ ] Crear la app «Streamlet» en https://dev.twitch.tv/console/apps:
  tipo de cliente **Público**, categoría «Broadcasting Suite», dirección
  `http://localhost`.
- [ ] Rellenar `MIDULIVE_TWITCH_CLIENT_ID` en `.env.local`.
- [ ] Probar seguidores en directo (alerta «¡Nuevo seguidor!»): hace falta
  volver a conectar Twitch para el permiso `moderator:read:followers`.

### YouTube (más largo; se puede dejar para después)
- [ ] Proyecto «Streamlet» en Google Cloud con YouTube Data API v3 y
  cliente OAuth «App de escritorio» → `MIDULIVE_YOUTUBE_CLIENT_ID` y
  `MIDULIVE_YOUTUBE_CLIENT_SECRET` en `.env.local`.
- [ ] Verificación de Google. Hasta entonces sale el aviso de «app no
  verificada» y sólo admite 100 usuarios en total. Pide política de
  privacidad, página de inicio en un dominio propio y un vídeo de demostración.
- [ ] Cambiar el chat de YouTube a `liveChatMessages.streamList` (una
  conexión continua). Hoy pregunta cada 4–12 s a 5 unidades cada vez, y la
  cuota de 10 000 unidades al día es **compartida entre todos los usuarios**
  del proyecto: da para unas 2–6 horas de directo en total.
- [ ] Cuando haya usuarios: pedir más cuota (auditoría de YouTube API).
- Mientras tanto YouTube funciona sin iniciar sesión, sólo con la clave fija.

### Después de rellenar `.env.local`
- [ ] `touch build.rs` y rehacer el paquete: `./scripts/package-deb.sh`,
  luego `sha256sum -c` en `dist/`.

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

## 4. Rendimiento y Windows

- Coste por repintado medido en Linux (release): frame del preview 0,28 ms,
  vúmetros 0,26 ms, tick de 1 s en directo 1,2 ms, repintado completo
  2,2 ms (≈1 vez por segundo). Sin cuellos de botella en la interfaz.
- Windows: compila sin avisos; clippy da 65 avisos de estilo (ninguno de
  corrección). **Nunca se ha ejecutado en un Windows real**: falta probarlo
  en un equipo con Windows (captura, audio por aplicación, codificador).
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
    GetSystemPowerStatus); sólo está compilada en cruzado.
- La cámara se elige por la altura del lienzo y se decodifica MJPEG en la
  CPU; el compositor espera a la GPU (`poll(Wait)`) en cada frame.
- La captura de pantalla no se pausa cuando su fuente no se ve.
- Windows: no se limita el búfer de envío (se ajusta solo al retardo);
  probar en un Windows real con un juego abierto.

### Pruebas
- Una prueba de interfaz que abre la ventana principal y termina enseguida,
  ejecutada sola, a veces falla o se cuelga al cerrar el proceso (≈1 de cada
  10; con el motor aún arrancando). Con la suite completa no pasa.

## 5. Publicar

- [ ] Commit de todo 0.5.0 (sólo cuando se pida).
- [ ] No publicar ni subir etiquetas hasta dar el OK.
- [ ] `prueba.flv` no va al repo.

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

### Pendientes de la ronda de ajustes
- Atajos globales (con la ventana sin foco) y atajos editables.
- Modo estudio (vista previa y programa) y más formatos de grabación (MKV).
- El asistente sólo activa el bitrate dinámico, nunca lo apaga (a
  propósito: es la red de seguridad).

### Asistente de configuración
- El ping sólo prueba la primera dirección del servidor (con IPv6 roto
  puede decir que no hay conexión).
- El tiempo de subida incluye el saludo TLS (unos pocos % de menos en
  conexiones rápidas).
- La cifra de subida en vivo puede salir alta en los primeros segundos.
- La bajada ignora `Content-Length` (depende de `Connection: close`).
- Falta una prueba de que `Config::load` marca la instalación nueva sólo
  cuando no existe el archivo.
- Los límites de Cloudflare para la prueba (40 MB de subida, protección
  anti-bots) sólo se probaron con 1–2 MB.

### Kick y seguidores de Twitch
- Las revocaciones que no son de permisos muestran el aviso de «vuelve a
  conectar para seguidores».
- El canal de Kick en Ajustes no se refresca tras conectar/desconectar en
  la misma ventana.
- Al escribir el canal de Kick se leen nombres a medias (sin espera).
- El resultado de Twitch en la línea de informe sale del estado en vivo; un
  error posterior al recargar puede cambiarlo.
- Errores de suscripción de Kick ignorados (dice «Conectado» sin mensajes).
- Los mensajes de Kick no se agrupan como los de Twitch.
- Un comentario de `youtube/api.rs` quedó sobre `update_title`.
- Un /comando sin destino muestra dos líneas de error.
- Una categoría vacía borra la de Twitch pero deja la de Kick.
- La búsqueda de categorías de Kick sin Twitch usa la API v1, que Kick
  podría retirar.

### Clips
- Activar/parar «Pistas separadas» en directo puede dejar un hueco de
  20–60 ms de audio en un clip.
