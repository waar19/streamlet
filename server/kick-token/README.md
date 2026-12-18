# Kick token server

Kick asks for the app's **client secret** to exchange the sign-in code and to
refresh a session. A desktop app can't keep a secret (anyone can pull it out
of the package), so this tiny Cloudflare Worker keeps it and does the
exchange. Streamlet sends it the same form it would send Kick, without the
secret; the Worker adds the app's ID and secret and forwards it to
`https://id.kick.com/oauth/token`.

It only accepts `POST /token` with `grant_type=authorization_code` (with the
PKCE `code_verifier` and the fixed redirect `http://localhost:51847/callback`)
or `grant_type=refresh_token`. Without the user's verifier or refresh token it
is useless to anyone else. It logs no bodies or tokens.

## Test

```sh
npm test        # node --test, no dependencies
```

## Deploy (needs your Cloudflare account; the free plan is enough)

```sh
npx wrangler login
npx wrangler secret put KICK_CLIENT_ID
npx wrangler secret put KICK_CLIENT_SECRET
npx wrangler deploy
```

`wrangler deploy` prints the address, e.g.
`https://streamlet-kick-token.<you>.workers.dev`. Then, in the app's
`.env.local`:

```sh
MIDULIVE_KICK_CLIENT_ID=...            # the same Client ID
MIDULIVE_KICK_TOKEN_URL=https://streamlet-kick-token.<you>.workers.dev/token
```

and rebuild (`touch build.rs` if `.env.local` is new).

To rotate the secret: change it at kick.com → Settings → Developer, then
`npx wrangler secret put KICK_CLIENT_SECRET` again. No new app build needed.
