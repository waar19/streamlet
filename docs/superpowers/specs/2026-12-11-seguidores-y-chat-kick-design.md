# Seguidores de Twitch y chat de Kick — diseño

Fecha: 2026-12-11 · Versión objetivo: 0.5.0 (sin publicar)

## Para qué

El usuario emite a la vez a Twitch y Kick (YouTube configurado pero sin usar en
esos directos). Quiere:

1. **Enterarse de quién le sigue**, para agradecerlo en directo: una alerta en
   pantalla para los espectadores y una línea en su panel de chat.
2. **Que el panel de chat refleje dónde está emitiendo de verdad**: hoy muestra
   Twitch y YouTube aunque YouTube no emita (y avisaba con un error rojo al
   escribir; eso ya está arreglado aparte), y no muestra Kick, donde también
   tiene espectadores.

Éxito: en un directo a Twitch + Kick, el panel muestra los mensajes de los dos
chats juntos, puede escribir en ambos, y cuando alguien le sigue en Twitch sale
la alerta en la emisión de Twitch y la línea en el panel.

## Decisiones del usuario

- Seguidores: **en el directo y en el panel**.
- Alertas en pantalla: **cada plataforma en su propia emisión** (las de Twitch,
  sólo en Twitch). Es lo que ya hace la fuente «Alertas de Twitch».
- Chat: **el de los destinos activos**, Twitch y Kick juntos, YouTube oculto
  mientras no emita.
- Kick: **híbrido** — leer por el canal en tiempo real que usa la web de
  kick.com; escribir por la API oficial con una app de Kick registrada por el
  usuario.
- Seguidores de Kick: **sólo Twitch por ahora** (ver «Qué no se hace»).

## Lo que se averiguó (prueba desechable del 2026-12-11)

- **Twitch**: EventSub por WebSocket ofrece `channel.follow` versión 2. Exige el
  permiso `moderator:read:followers` y un token de usuario; la condición lleva
  `broadcaster_user_id` y `moderator_user_id` (los dos, el propio usuario).
- **Kick, leer**: la API oficial sólo entrega chat y eventos por webhook a una
  URL pública, inviable en una app de escritorio. La web de kick.com ya no usa
  Pusher (la clave que circula responde «App key not in this cluster»): usa un
  servidor Centrifugo propio. Flujo comprobado, sin iniciar sesión:
  1. `GET https://kick.com/api/v2/channels/{slug}` → `id` (canal) y
     `chatroom.id`.
  2. `POST https://web.kick.com/api/v1/realtime/channels/{id}/chat/connection`
     con `{"client":{"id":<uuid>,"type":"web"},"capabilities":{"accepted_providers":[{"provider":"centrifugo"}]}}`
     → `data.connections[0].credentials.url` (hoy
     `wss://realtime.us-east-1.platform.kick.com/connection/websocket`).
  3. `POST https://web.kick.com/api/v1/realtime/auth/connection` con
     `{"client_id":<el mismo uuid>}` → `data.token`.
  4. WebSocket (cabecera `Origin: https://kick.com` y un User-Agent de
     navegador; protocolo JSON de Centrifugo): `{"id":1,"connect":{"token":…,"name":"js"}}`,
     luego `{"id":2,"subscribe":{"channel":"chatrooms.{chatroom_id}.v2"}}`.
     La respuesta a `connect` trae `ttl` (2700 s) y `ping` (25 s): el servidor
     manda `{}` y hay que contestar `{}`.
  5. Cada mensaje llega como `push.pub.data = {"event":"App\\Events\\ChatMessageEvent","data":"<JSON en texto>"}`
     con `id`, `content`, `created_at`, `sender {id, username, identity {color, badges}}`.
     Los emotes van en el texto como `[emote:ID:nombre]`.
  Cómo se probó: con `curl` y con Python (`urllib` + `websockets`), mandando
  sólo un User-Agent de navegador; Cloudflare no puso ningún reto. **No** se ha
  probado con el cliente HTTP propio de la app (`src/twitch/http.rs`, rustls):
  la primera tarea de Kick debe ser esa comprobación. Si Cloudflare bloquea al
  cliente propio pese al User-Agent, se para y se consulta antes de cambiar de
  pila HTTP (afectaría a la compilación para Windows).
- **Kick, seguidores**: en 70 s un canal grande ganó 4 seguidores y el canal
  público no emitió ningún evento. No hay forma de saber quién sigue sin webhook
  o sin la sesión de la web.
- **Kick, escribir**: `POST https://api.kick.com/public/v1/chat` con
  `{"content","type":"user","broadcaster_user_id"}`, permiso `chat:write`.
  Inicio de sesión OAuth 2.1 (código + PKCE) en `https://id.kick.com/oauth/authorize`
  y `/oauth/token`; **el intercambio exige `client_secret`** (también al
  renovar) y el `redirect_uri` debe coincidir exactamente con el registrado en
  la app de Kick. `GET https://api.kick.com/public/v1/channels` (permiso
  `channel:read`) sin parámetros devuelve el canal del usuario: `slug`,
  `broadcaster_user_id`.
  Esto sale de la documentación de Kick, **no se ha probado**: hace falta una
  app de Kick registrada por el usuario. Se valida con él al final de la parte
  de escritura (registrar la app con la dirección de vuelta, conectar, renovar
  el token y enviar un mensaje). Si Kick rechazara `http://localhost` con
  puerto, se vuelve al diseño antes de seguir.

## Enfoques considerados

1. **Híbrido** (elegido): lectura por el canal en tiempo real de la web, escritura
   por la API oficial. Chat completo sin servidor propio. Riesgo: la lectura no
   es un contrato público; Kick ya la cambió una vez (Pusher → Centrifugo). Si
   falla, el chat de Kick queda en silencio con un aviso y el resto sigue igual.
2. **Sólo lo oficial** con un túnel (cloudflared/ngrok) para recibir webhooks:
   soporte oficial y daría seguidores de Kick, pero obliga a otro programa
   abierto en cada directo y una URL pública. Descartado por frágil de usar.
3. **Kick sólo lectura**: lo más sencillo, sin registrar app; no permite
   escribir en Kick. Queda como el modo en que funciona el híbrido cuando no hay
   cuenta de Kick conectada.

## Qué se construye

### 1. Seguidores de Twitch

- Añadir `moderator:read:followers` a `twitch::api::SCOPES`. Las cuentas ya
  conectadas no lo tienen: `missing_scopes` ya existe; el panel de Twitch y la
  línea del chat deben decir que hay que volver a conectar para ver seguidores,
  sin cortar el resto (chat, título).
- Cliente EventSub por WebSocket (`wss://eventsub.wss.twitch.tv/ws`), en su
  propio hilo, mientras haya cuenta de Twitch conectada (con o sin directo):
  - Al `session_welcome`, crear la suscripción `channel.follow` v2 por Helix
    (`POST /helix/eventsub/subscriptions`, transporte `websocket` con el
    `session_id`) antes de 10 s.
  - Respetar `session_keepalive` (si pasa `keepalive_timeout_seconds` sin nada,
    reconectar), `session_reconnect` (abrir `reconnect_url` y cerrar la vieja al
    recibir su welcome; las suscripciones se conservan) y `revocation`.
  - Reconexión con espera creciente, como el IRC.
  - Token caducado: el mismo camino de renovación que ya usa la cuenta.
- Al llegar un seguidor:
  - **Panel**: una línea «{nombre} te sigue» (y «… started following» en
    inglés) con el estilo de los avisos de suscripción.
  - **Directo**: nuevo `TwitchAlertEvent::Follow` en la cola de
    `chat/twitch_alerts.rs`, con su foto como las demás. Texto «¡Nuevo
    seguidor!» / «New follower!». `TwitchAlertStyle` gana `follows: bool`
    (por defecto `true`, `#[serde(default)]` para configs viejas) y su casilla
    en las propiedades de la fuente, junto a suscripciones, renovaciones y
    regalos. Sale sólo en la emisión de Twitch, como el resto de esa fuente.
  - **Una vez por persona y sesión de la app**: quien deja de seguir y vuelve
    no repite la alerta (evita el abuso de seguir/dejar de seguir).

### 2. Chat de Kick

- **Ajustes → Emisión → Kick** (nueva sección, junto a la de Twitch):
  - «Canal» (nombre en kick.com). Con él basta para **leer** el chat.
  - «Client ID» y «Client secret» de la app de Kick del usuario, con
    instrucciones breves: registrarla en kick.com → Ajustes → Desarrollador, con
    la dirección de vuelta `http://localhost:51847/callback` y los permisos
    `user:read`, `channel:read`, `channel:write`, `chat:write`.
  - «Conectar» abre el navegador; la vuelta la recoge un servidor local en el
    puerto fijo 51847 (con PKCE y `state`, como el de YouTube). Al conectar se
    rellena «Canal» con el `slug` de la cuenta, y mientras haya cuenta el
    campo no se edita: se lee y se escribe siempre en el canal propio.
    «Desconectar» la olvida y deja «Canal» editable con el mismo valor.
  - La cuenta (tokens, `broadcaster_user_id`, `slug`) se guarda como la de
    YouTube, en el archivo de configuración con permisos 600. El secreto nunca
    sale en el registro.
- **Lectura**: módulo `src/kick/` con el flujo comprobado arriba, en un hilo
  propio:
  - Activa cuando hay «Canal» y (no se está emitiendo, o hay un destino Kick
    activo en la emisión).
  - Al acercarse el `ttl`, o si se cierra, vuelve a pedir token y conectar;
    reconexión con espera creciente.
  - Mensajes a `combined::Message` con `Platform::Kick`; color y nombre del
    autor; emotes `[emote:ID:nombre]` como imágenes
    `https://files.kick.com/emotes/{ID}/fullsize`.
  - Eventos que no sean `ChatMessageEvent` se ignoran (registro en `debug`).
  - Si el flujo falla de forma persistente (la web cambió), una sola línea en
    el panel: «Kick: no se puede leer el chat (puede que Kick haya cambiado su
    web)» y reintentos espaciados. Nunca afecta a la emisión ni a Twitch/YouTube.
- **Escritura**: si hay cuenta de Kick conectada, enviar por la API oficial. El
  mensaje propio aparece cuando vuelve por el canal de lectura (como Twitch con
  el eco del IRC), no antes. Sin cuenta, Kick es sólo lectura.
- **Fuente «Chat» del directo**: incluye los mensajes de Kick con su logo, con
  el mismo cupo por plataforma (`FEED_LINES`) que Twitch y YouTube.

### 3. Panel de chat: los destinos activos

- Un chat se muestra si su plataforma está conectada (Kick: hay «Canal») y,
  **mientras se emite, sólo si un destino activo es de esa plataforma**. Sin
  emitir, se muestran todos los conectados (para hablar antes de empezar).
  YouTube, además, sólo cuando tiene un directo con chat, como hoy.
- Los puntos de estado de la cabecera, uno por chat mostrado (Kick incluido).
- El selector de envío pasa de Todos/Twitch/YouTube a «Todos» más una opción
  por cada chat mostrado en el que se puede escribir. «Todos» envía sólo a esos
  (generaliza `send_route`). Los comandos `/…` siguen siendo sólo de Twitch.
- Al dejar de mostrarse un chat no se borran sus mensajes; sólo dejan de
  llegar nuevos.

### 4. Información del stream en todas las plataformas

Petición del usuario (2026-12-11, tras aprobar lo anterior): «los títulos en
Kick también y en las demás, todo debe funcionar igual». Hoy la pestaña
«Información del stream» sólo existe con Twitch conectado y sólo cambia Twitch.

- La pestaña aparece si hay **alguna** cuenta conectada (Twitch, Kick o
  YouTube).
- Un mismo formulario (título, categoría, etiquetas, idioma) y una fila
  «Aplicar en» con una casilla por plataforma conectada; marcadas por defecto
  las que tienen un destino activo. «Guardar» aplica a las marcadas, cada una
  en su hilo, y dice el resultado por plataforma («Twitch ✓ · Kick: …»).
- **Twitch**: como hoy (título, categoría, etiquetas, idioma).
- **Kick**: `PATCH https://api.kick.com/public/v1/channels` con `stream_title`,
  `category_id` y `custom_tags` (máx. 10), permiso `channel:write` (se añade a
  los permisos que pide «Conectar» de Kick). La categoría elegida en la lista
  (de Twitch) se busca en Kick por nombre exacto, sin distinguir mayúsculas,
  con su API de categorías; si no hay coincidencia, en Kick se cambia el
  título y las etiquetas y se avisa de que la categoría no existe allí. Sin
  cuenta de Kick conectada, Kick no sale en «Aplicar en».
- **YouTube**: sólo el título (`liveBroadcasts.update`, parte `snippet`,
  conservando lo demás del `snippet`) del directo activo o programado; la API
  no permite fijar el juego. Sin directo de YouTube, no sale en «Aplicar en».
- El formulario se rellena con lo de Twitch si está conectado; si no, con lo
  de Kick; si no, con el título del directo de YouTube.
- Al conectar Kick se piden `user:read channel:read channel:write chat:write`.
  Sin cuenta de Twitch, la búsqueda de categorías usa la de Kick.

## Qué no se hace

- Seguidores de Kick (ni con nombre ni contando): sin vía para escritorio.
- Suscripciones, regalos, «kicks» y moderación de Kick.
- Alertas en pantalla para la emisión de Kick (no hay eventos que mostrar).
- Cambios en el chat de YouTube más allá de ocultarlo.

## Lo que no puede pasar

- Que el chat o los seguidores afecten a la emisión: todo va en hilos propios,
  sin esperar a la red en el hilo de la interfaz.
- Que un fallo de Kick tumbe o ensucie Twitch/YouTube.
- Que aparezcan tokens o el secreto de Kick en el registro o en avisos.
- Que una cuenta de Twitch ya conectada deje de funcionar por el permiso
  nuevo: sigue todo menos los seguidores, y se dice cómo arreglarlo.

## Restricciones

- Rust 2024, GPUI; WebSocket con `tungstenite` (síncrono, con rustls, que ya es
  dependencia) — decisión mía: el proyecto usa hilos y E/S bloqueante, no
  tokio. Debe compilar también para Windows (`x86_64-pc-windows-gnu`).
- Textos en español e inglés con `tr`/`trf`.
- Sin `rustfmt`. Sin commits ni publicación salvo que el usuario lo pida.
- Pruebas sin red: el análisis de mensajes de EventSub y de Kick se prueba con
  ejemplos fijos; la lógica de qué chats se muestran y a dónde se envía, con
  funciones puras.

## Decisiones mías (revisables)

- Puerto fijo 51847 para la vuelta del inicio de sesión de Kick (Kick exige la
  dirección exacta; un puerto aleatorio no sirve).
- «Canal» de Kick escrito a mano permite leer sin registrar ninguna app; con
  cuenta conectada, el canal es siempre el de la cuenta.
- Una alerta de seguidor por persona y sesión.
- EventSub conectado siempre que haya cuenta, no sólo en directo, para ver los
  seguidores en el panel también fuera del directo.
- Kick entra en la fuente «Chat» del directo como las otras plataformas.
- «Aplicar en» marcado por defecto según los destinos activos; categoría de
  Kick buscada por nombre exacto; en YouTube sólo el título.

## Queda para quien lo construya

- Formato exacto de la línea de seguidor en el panel y de la alerta, dentro del
  estilo existente.
- Insignias de Kick (moderador, suscriptor…) si el mensaje las trae; si no, sin
  insignias.
- Dónde exactamente se cruza «destinos activos» con el estado de cada chat.
