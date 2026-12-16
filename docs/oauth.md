# Browser sign-in (OAuth 2.0)

Google and Microsoft accounts sign in through the browser. Each needs a
client ID registered for Postnova. They are read at **run time** from the
environment, or baked in at **build time** from the same variables.

| Variable | Needed for |
|---|---|
| `POSTNOVA_GOOGLE_CLIENT_ID` | Gmail / Google Workspace |
| `POSTNOVA_GOOGLE_CLIENT_SECRET` | Gmail (Google requires it even for desktop apps; it is not secret) |
| `POSTNOVA_MICROSOFT_CLIENT_ID` | Outlook.com / Microsoft 365 (optional: Postnova's own is built in) |

With one set, *Add account* shows a **Sign in with Google** (or Microsoft)
button: you pick the account on the provider's page, and the address and
name come back with the sign-in (the `openid email profile` scopes), so
nothing needs typing. Typing the address works too.

Without the Google ones, Gmail falls back to an app password.

Every build carries Postnova's Microsoft client ID, so Microsoft accounts
sign in with no setup; `POSTNOVA_MICROSOFT_CLIENT_ID` replaces it. Release
builds and the packages built from `main` (`release.yml`, `package.yml`)
also carry Postnova's Google client ID. The Google client secret comes from the repository
secret `POSTNOVA_GOOGLE_CLIENT_SECRET`; a build without it (a fork) leaves
Google sign-in out. A desktop app's client ID is not a secret: it ships
inside the app. The app is registered for personal and work or school
accounts, with the loopback redirect URIs `http://127.0.0.1` and
`http://127.0.0.1/` on the *Mobile and desktop applications* platform.

## Google

1. Google Cloud Console → APIs & Services → Library: enable the **CardDAV API**
   (contacts), the **CalDAV API** and the **Google Calendar API** (events,
   and the list of calendars), and the **People API** (colleagues' photos on
   Google Workspace). Mail needs none of them.
2. APIs & Services → Credentials → *Create OAuth client ID* → **Desktop app**.
3. OAuth consent screen: add the scopes `openid`, `email`, `profile`,
   `https://mail.google.com/`,
   `https://www.googleapis.com/auth/carddav`,
   `https://www.googleapis.com/auth/calendar` and
   `https://www.googleapis.com/auth/directory.readonly`. While the app is in *Testing*,
   add your Google account as a test user; for a Google Workspace domain, an
   *Internal* app needs no verification.
4. Use the client ID and secret above.

On Google Workspace, colleagues' photos come from the organization's
directory: Google's contact cards carry no photos. An account that signed in
before Postnova asked for the directory keeps initials until it is removed
and added again.

Contacts and the calendar come only with browser sign-in: an account added
with an app password keeps mail only. To switch, remove the account and add
it again with *Sign in with Google*, and tick contacts and calendar on
Google's consent screen.

## Microsoft

1. Azure portal → App registrations → New registration.
   Supported account types: *personal and organizational accounts*.
2. Authentication → Add a platform → **Mobile and desktop applications** →
   redirect URI `http://localhost`. Allow public client flows.
3. API permissions → *Office 365 Exchange Online* (or "APIs my organization uses")
   → delegated `IMAP.AccessAsUser.All`, `SMTP.Send`, plus `offline_access`,
   and from Microsoft Graph `openid`, `email` and `profile`.

## Other servers

For any other server with OAuth sign-in, pick *Sign in with → Browser*
in the account form and fill in the authorization URL, token URL, client ID
and scopes under *Server settings*.

## How it works

Authorization-code flow with PKCE and a one-shot loopback redirect on
`127.0.0.1` (RFC 8252). Tokens are stored in the desktop keyring and the
access token is refreshed automatically before it expires.

The names used before the rename (`COSMIC_MAIL_GOOGLE_CLIENT_ID` and so on) still work.
