# Sign-in with Google, GitHub, Microsoft or your own OpenID provider

Signing in with a provider also signs people up: the first time someone uses a provider, an account is created
for them (categories included). The very first person on a fresh install becomes the administrator. Administrators
can switch sign-up off in **Settings → Administrator**.

Nothing here needs code changes. You register an "app" with each provider, then put its keys in `api/.env`.

## 1. Know your redirect URL

It is `PUBLIC_URL` (defaults to `WEB_ORIGIN`) plus `/api/v1/auth/oauth/<id>/callback`, where `<id>` is the `id` you
choose below. For `https://pennypilot.example.com` and id `google`:

    https://pennypilot.example.com/api/v1/auth/oauth/google/callback

After the API starts, **Settings → Administrator → Sign-in providers** shows the exact URL for each configured
provider, with a copy button.

Google and Microsoft only accept `https://` URLs (or `http://localhost`). GitHub accepts both.

## 2. Register the app

**Google** – console.cloud.google.com → APIs & Services → OAuth consent screen (External; add yourself as a test
user while it is in "Testing") → Credentials → Create credentials → OAuth client ID → *Web application* → add the
redirect URL. Copy the client ID and secret.

**GitHub** – github.com → Settings → Developer settings → OAuth Apps → New OAuth App. Set the callback URL to the
redirect URL. Generate a client secret. (Users whose email is private still work: the app falls back to GitHub's
own noreply address, and only *verified* emails are ever used.)

**Microsoft** – entra.microsoft.com → App registrations → New registration. Supported account types: pick the one
you need (use `tenant` = `common` for any Microsoft account, or your tenant ID to restrict). Redirect URI platform:
*Web*. Then Certificates & secrets → New client secret (copy the **Value**).

**Your own OpenID Connect server** (Authelia, Keycloak, Authentik, Pocket ID, Zitadel…) – create a confidential
client with the redirect URL and scopes `openid email profile`; use its issuer URL.

## 3. Put the keys in `api/.env`

Fill in the ID and secret for each provider you want. Leave both blank to keep one switched off.

    PUBLIC_URL=https://your.domain
    GOOGLE_CLIENT_ID=1234.apps.googleusercontent.com
    GOOGLE_CLIENT_SECRET=GOCSPX-...
    GITHUB_CLIENT_ID=Iv1.abc
    GITHUB_CLIENT_SECRET=...
    MICROSOFT_CLIENT_ID=...
    MICROSOFT_CLIENT_SECRET=...
    MICROSOFT_TENANT=common          # optional: "common" or your tenant ID
    OIDC_ISSUER=https://auth.example.com   # your own OpenID Connect server
    OIDC_CLIENT_ID=...
    OIDC_CLIENT_SECRET=...
    OIDC_NAME=Company SSO            # optional button label

The ids are `google`, `github`, `microsoft` and `oidc`, which is what appears in the redirect URL. Setting only
one of a provider's ID and secret stops the API with a clear message.

Need several OpenID servers, or custom ids? Use `AUTH_PROVIDERS` instead, a one-line JSON array:
`'[{"id":"sso","kind":"oidc","issuer":"https://auth.example.com","client_id":"...","client_secret":"..."}]'`.
Both can be used together.

Restart the API. A button per provider appears on the sign-in page.

## How accounts are matched (so nobody gets locked out or hijacked)

* A provider identity is matched on its issuer and subject ID, never on email alone.
* If the email already belongs to a **password** account, the provider is *not* merged automatically (email is not
  verified for password sign-ups). Sign in with the password and link the provider in **Settings → Sign-in
  methods**.
* If the provider doesn't confirm the email address, no account is created.
* You can't unlink your only way to sign in.
