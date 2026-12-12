# Conectar cuentas sin crear apps

## Por qué

Hoy, para conectar Twitch, YouTube o Kick, el usuario tiene que registrar su
propia app en cada plataforma y pegar el Client ID (y secreto) en Ajustes.
Es la parte más difícil de empezar. Queremos que quien instale Streamlet sólo
pulse «Conectar».

## Decisión

Una sola app «Streamlet» por plataforma, registrada una vez por quien publica
Streamlet, y metida en la build (`.env.local`, que no va a git).

- **Twitch:** cliente «Público» con device flow. Sólo el Client ID, que no es
  secreto. Ya está soportado (`MIDULIVE_TWITCH_CLIENT_ID`).
- **YouTube:** cliente «App de escritorio» de Google. Ya está soportado
  (`MIDULIVE_YOUTUBE_CLIENT_ID/SECRET`). Límites hasta que Google la
  verifique: aviso de app no verificada y 100 usuarios. La cuota diaria se
  comparte; pasar el chat a `streamList` va en otro cambio.
- **Kick:** su canje de código exige el secreto. Elegido por el usuario: un
  **servidor pequeño** (Cloudflare Worker) guarda el secreto y canjea. El
  secreto nunca va en la app.

Opciones descartadas para Kick: meter el secreto en la app (se puede sacar del
`.deb` y suplantar a Streamlet).

## Servidor de Kick (`server/kick-token/`)

- `POST /token`, cuerpo de formulario, como el de Kick.
- Sólo `grant_type` = `authorization_code` (con `code`, `code_verifier` y
  `redirect_uri` igual a `http://localhost:51847/callback`) o `refresh_token`.
- Pone `client_id` y `client_secret` de sus secretos (`KICK_CLIENT_ID`,
  `KICK_CLIENT_SECRET`); ignora los que mande el cliente.
- Reenvía a `https://id.kick.com/oauth/token` y devuelve estado y cuerpo tal
  cual.
- No registra cuerpos ni tokens. Cuerpo máximo 4 KB. Otra ruta o método: 404/405.
- Sin el `code_verifier` del equipo del usuario o su refresh token no sirve de
  nada: equivale a un cliente público.

## App

- `MIDULIVE_KICK_CLIENT_ID` y `MIDULIVE_KICK_TOKEN_URL` al compilar (o en el
  entorno). Con los dos, la app usa esa app y canjea en el servidor, sin
  secreto; Ajustes no pide Client ID ni secreto.
- Sin ellos, sigue como hoy: app propia pegada en Ajustes, canje directo con
  Kick.
- Los errores no muestran tokens ni el secreto.

## Fuera de esto

Registrar las apps y desplegar el servidor lo hace quien publica Streamlet
(cuentas suyas); se deja una guía paso a paso. Nada se publica sin su OK.
