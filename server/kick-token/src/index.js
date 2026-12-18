// Canje de inicio de sesión de Kick para Streamlet.
//
// Kick exige el secreto de la app para canjear el código y renovar la
// sesión. El secreto vive aquí (secretos del Worker), nunca en la app. Sin el
// `code_verifier` del equipo del usuario o su refresh token, esto no sirve de
// nada a nadie: equivale a un cliente público.
//
// No registra cuerpos ni tokens.

const KICK_TOKEN = "https://id.kick.com/oauth/token";
const REDIRECT = "http://localhost:51847/callback";
const MAX_BODY = 4096;

const reply = (status, error) =>
  new Response(JSON.stringify({ error }), { status, headers: { "content-type": "application/json" } });

/** El formulario que se manda a Kick, o el error para el cliente. */
export function kickForm(input, env) {
  const grant = input.get("grant_type");
  const form = new URLSearchParams({ grant_type: grant ?? "" });
  if (grant === "authorization_code") {
    const [code, verifier] = [input.get("code"), input.get("code_verifier")];
    if (!code || !verifier) return { error: "missing code or code_verifier" };
    if (input.get("redirect_uri") !== REDIRECT) return { error: "unexpected redirect_uri" };
    form.set("code", code);
    form.set("code_verifier", verifier);
    form.set("redirect_uri", REDIRECT);
  } else if (grant === "refresh_token") {
    const refresh = input.get("refresh_token");
    if (!refresh) return { error: "missing refresh_token" };
    form.set("refresh_token", refresh);
  } else {
    return { error: "unsupported grant_type" };
  }
  form.set("client_id", env.KICK_CLIENT_ID);
  form.set("client_secret", env.KICK_CLIENT_SECRET);
  return { form };
}

export default {
  async fetch(request, env) {
    if (new URL(request.url).pathname !== "/token") return reply(404, "not found");
    if (request.method !== "POST") return reply(405, "use POST");
    if (!env.KICK_CLIENT_ID || !env.KICK_CLIENT_SECRET) return reply(503, "server not configured");
    const body = await request.text();
    if (body.length > MAX_BODY) return reply(413, "body too large");
    const { form, error } = kickForm(new URLSearchParams(body), env);
    if (error) return reply(400, error);
    const kick = await fetch(KICK_TOKEN, {
      method: "POST",
      headers: { "content-type": "application/x-www-form-urlencoded", accept: "application/json" },
      body: form.toString(),
    });
    return new Response(await kick.text(), {
      status: kick.status,
      headers: { "content-type": kick.headers.get("content-type") ?? "application/json", "cache-control": "no-store" },
    });
  },
};
