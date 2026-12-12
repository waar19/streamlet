// Pruebas del canje de Kick: `node --test` (sin dependencias).
import { test } from "node:test";
import assert from "node:assert/strict";
import worker from "../src/index.js";

const env = { KICK_CLIENT_ID: "app-id", KICK_CLIENT_SECRET: "app-secret" };
const REDIRECT = "http://localhost:51847/callback";

function post(body, path = "/token") {
  return new Request(`https://kick.example${path}`, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams(body).toString(),
  });
}

/** Sustituye `fetch` y apunta lo que se manda a Kick. */
function fakeKick(status = 200, reply = { access_token: "a", refresh_token: "r" }) {
  const sent = [];
  globalThis.fetch = async (url, init) => {
    sent.push({ url, form: new URLSearchParams(init.body) });
    return new Response(JSON.stringify(reply), { status, headers: { "content-type": "application/json" } });
  };
  return sent;
}

test("exchanges a code adding the app's id and secret", async () => {
  const sent = fakeKick();
  const res = await worker.fetch(
    post({ grant_type: "authorization_code", code: "c", code_verifier: "v", redirect_uri: REDIRECT, client_id: "otro", client_secret: "falso" }),
    env,
  );
  assert.equal(res.status, 200);
  assert.deepEqual(await res.json(), { access_token: "a", refresh_token: "r" });
  assert.equal(sent.length, 1);
  assert.equal(sent[0].url, "https://id.kick.com/oauth/token");
  const f = sent[0].form;
  assert.equal(f.get("client_id"), "app-id", "ignora el que manda el cliente");
  assert.equal(f.get("client_secret"), "app-secret");
  assert.equal(f.get("code"), "c");
  assert.equal(f.get("code_verifier"), "v");
  assert.equal(f.get("redirect_uri"), REDIRECT);
});

test("refreshes a session", async () => {
  const sent = fakeKick();
  const res = await worker.fetch(post({ grant_type: "refresh_token", refresh_token: "r1" }), env);
  assert.equal(res.status, 200);
  assert.equal(sent[0].form.get("refresh_token"), "r1");
  assert.equal(sent[0].form.get("client_secret"), "app-secret");
});

test("passes Kick's rejection through", async () => {
  fakeKick(401, { error: "invalid_grant" });
  const res = await worker.fetch(post({ grant_type: "refresh_token", refresh_token: "viejo" }), env);
  assert.equal(res.status, 401);
  assert.deepEqual(await res.json(), { error: "invalid_grant" });
});

test("refuses anything else without calling Kick", async () => {
  const sent = fakeKick();
  const cases = [
    [post({ grant_type: "client_credentials" }), 400],
    [post({ grant_type: "authorization_code", code: "c", code_verifier: "v", redirect_uri: "https://evil.example/cb" }), 400],
    [post({ grant_type: "authorization_code", code: "c", redirect_uri: REDIRECT }), 400],
    [post({ grant_type: "refresh_token" }), 400],
    [post({ grant_type: "refresh_token", refresh_token: "r" }, "/otra"), 404],
    [new Request("https://kick.example/token"), 405],
    [post({ grant_type: "refresh_token", refresh_token: "x".repeat(5000) }), 413],
  ];
  for (const [req, status] of cases) {
    const res = await worker.fetch(req, env);
    assert.equal(res.status, status, `${req.method} ${new URL(req.url).pathname}`);
  }
  assert.equal(sent.length, 0);
});

test("without its secrets it says so instead of calling Kick", async () => {
  const sent = fakeKick();
  const res = await worker.fetch(post({ grant_type: "refresh_token", refresh_token: "r" }), {});
  assert.equal(res.status, 503);
  assert.equal(sent.length, 0);
});
