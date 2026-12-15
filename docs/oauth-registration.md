# Registering Birdsong with Google and Microsoft

Birdsong signs in to mail with an app registration. You make one at Google and one at Microsoft, once. Until you do, each person must enter their own client ID, and accounts that use another mail app's ID stay on it.

Facts checked on 2026-12-15. Items marked **(not confirmed)** have no clear official source.

## Know this first

- **A school or company admin must probably approve Birdsong.** Microsoft's default policy lets users approve IMAP access only for a short list of mail apps. Thunderbird is on that list. Birdsong is not. [[M1]](#sources)
- **Do not leave the Google app in Testing.** In Testing, Google ends each sign-in after 7 days. Press **Publish app**. [[G1]](#sources)
- **Google allows 100 new users in total without verification.** The count covers the life of the project and cannot be reset. [[G1]](#sources)
- **Public release needs Google verification.** That needs a website and a privacy policy. Your own use does not. [[G2]](#sources)

## Google

Open [console.cloud.google.com](https://console.cloud.google.com).

1. Create a new project. Name it `Birdsong`.
2. Open **APIs & Services → Library**. Enable the **Gmail API**. This puts its scopes in the list in step 6. If you link Google Calendar, also enable the **Google Calendar API**.
3. Open **Google Auth Platform** and press **Get started**. Enter the app name `Birdsong` and a support address. [[G3]](#sources)
4. For the audience, choose **External**. Do not choose **Personal**: it permits only the one account that made the app, and you cannot change it later. [[G3]](#sources)
5. Open **Audience** and press **Publish app**. The status must read **In production**.
6. Open **Data Access → Add or remove scopes**. Add:
   - `https://mail.google.com/` (restricted; needed for IMAP and SMTP)
   - `openid`
   - `.../auth/userinfo.email`, which is the `email` scope
   - `https://www.googleapis.com/auth/calendar.readonly`, only for Google Calendar links
7. Open **Clients → Create client**. Choose **Desktop app**. Press **Create**.
8. Copy the client ID and the client secret now. Google shows the full secret only once. [[G4]](#sources)

There is no redirect URI to enter for a Desktop app. Birdsong uses `http://127.0.0.1:<free port>` with PKCE. [[G5]](#sources)

### What to expect

- Before verification, Google shows an "unverified app" page. Choose **Advanced**, then continue to Birdsong. **(exact button text not confirmed)**
- If you keep the app in Testing, only the test users you add can sign in (maximum 100), and each sign-in ends after 7 days. [[G1]](#sources)
- Google deletes a client that nobody uses for six months. It sends an email 30 days before. [[G4]](#sources)
- A Google password change ends the sign-in, because the token has a Gmail scope. A token unused for six months also ends. [[G6]](#sources)
- A Workspace admin can block the app. The error is `admin_policy_enforced`. [[G6]](#sources)
- The Desktop client secret is not really secret. Google says a desktop app cannot keep one. [[G5]](#sources) Keep it out of the repository in any case.

### Verification, for a public release

Google requires: [[G7]](#sources) [[G8]](#sources)

- **A home page.** It must be public and describe Birdsong. It must be on a domain you own and have verified in Google Search Console. A store listing is not enough.
- **A privacy policy.** It must be on the same domain. The home page and the consent screen must link to it. It must say how Birdsong accesses, uses, stores and shares Google data. Say that mail stays on the Mac. Say clearly that the assistant sends message text to Anthropic when a person uses it.
- **A demo video** of the sign-in and of how Birdsong uses the scope. Put it on YouTube as Unlisted.
- **A reason for the scope.** Mail clients are a permitted use. [[G9]](#sources)

Google estimates about 6 weeks for a restricted scope. [[G10]](#sources)

**Security assessment (CASA): ask Google before you plan for it.** The developer docs require it if you "store or transmit restricted scope data on servers". [[G7]](#sources) Birdsong has no server. But other Google pages say that every app with a restricted scope needs a yearly assessment. [[G11]](#sources) Also, the assistant sends mail text to Anthropic, and Google may count that as a transfer to a server. An exemption for Birdsong is **(not confirmed)**. Google does not charge for the assessment, but the assessor can. [[G10]](#sources)

## Microsoft

Open [entra.microsoft.com](https://entra.microsoft.com). Microsoft asks for an Azure account with an active subscription. [[M2]](#sources) Use a tenant you control, not your school's. An app cannot move to another tenant later. [[M2]](#sources)

1. Open **Entra ID → App registrations → New registration**.
2. Enter the name `Birdsong`. Admins see this name.
3. Under **Supported account types**, choose **Any Entra ID Tenant + Personal Microsoft accounts**.
4. Press **Register**. Copy the **Application (client) ID** from **Overview**. [[M2]](#sources)
5. Open **Authentication → Add Redirect URI → Mobile and desktop applications**. [[M3]](#sources) Enter exactly `http://localhost` as a custom URI, then press **Configure**. Do not add a port: Microsoft ignores the port for `localhost`. Do not use `127.0.0.1`: the form refuses it. [[M4]](#sources)
6. Open **API permissions → Add a permission → APIs my organization uses → Office 365 Exchange Online → Delegated permissions**. Add `IMAP.AccessAsUser.All` and `SMTP.Send`. **(not confirmed that a new tenant lists this API; if it does not, look for both permissions under Microsoft Graph → Delegated permissions)**
7. Add **Microsoft Graph → Delegated permissions**: `offline_access`, `openid`, `email`, `profile`. Add `Calendars.Read` and `User.Read` only for Outlook Calendar links.

Do not create a client secret. A desktop app must not use one. [[M5]](#sources)

Microsoft has no "testing" state and no user limit in these docs.

### What a school or company admin must do

Send the admin this link. Put the client ID in it:

```
https://login.microsoftonline.com/organizations/adminconsent?client_id=<client ID>
```

1. The admin signs in. The role must be at least **Cloud Application Administrator**. [[M6]](#sources)
2. The admin reviews the permissions and accepts. The link asks for the permissions from steps 6 and 7, so add those first.
3. The browser then goes to `http://localhost` and shows an error page. That is expected. **(not confirmed)**
4. If mail cannot be sent, the admin must also turn on **Authenticated SMTP** for the mailbox. Security defaults turn it off. [[M7]](#sources)

The admin can refuse. Then the account must stay on its current sign-in, or you can read that mail through Apple Mail. Birdsong changes nothing until the new sign-in works.

### Publisher verification

It adds a blue "verified" badge and is free. Without it, some organizations block or warn about the app. It needs: [[M8]](#sources)

- a verified Microsoft AI Cloud Partner Program account,
- an app registered with a work or school account, not a personal Microsoft account,
- a publisher domain that is not `*.onmicrosoft.com`.

It does **not** remove the need for admin approval of IMAP under the default policy, which names permissions and not publishers. [[M1]](#sources)

## Put the IDs in a build

Make the file `~/.config/birdsong/oauth.env`. It is outside the repository. Never commit it.

```
BIRDSONG_GOOGLE_CLIENT_ID=....apps.googleusercontent.com
BIRDSONG_GOOGLE_CLIENT_SECRET=...
BIRDSONG_MICROSOFT_CLIENT_ID=...
```

```bash
chmod 600 ~/.config/birdsong/oauth.env
scripts/bundle-rs.sh out
```

The script says for each provider whether an ID is built in. Each provider is optional. `BIRDSONG_OAUTH_ENV` selects another file. A plain `cargo build` reads only the environment.

Then, in Birdsong:

- **Sign in with Google** and **Sign in with Microsoft** need no setup. An ID that a person enters under **Advanced** wins.
- **Accounts** shows **Move to Birdsong's sign-in** on each account that uses another app's ID. Press it and sign in with the same address. No mail is downloaded again. If anything fails, the account stays as it was.
- Update the installed command-line tool at the same time (`BIRDSONG_INSTALL=1`). A moved account has a new token format that older builds cannot read.

## Fastmail

A Fastmail account whose ID starts with `35f141` uses Thunderbird's ID: it is in [Thunderbird's source](https://github.com/mozilla/releases-comm-central/blob/master/mailnews/base/src/OAuth2Providers.sys.mjs). Birdsong has no Fastmail registration. Today, the way off it is to add the account again with an app password. Fastmail now lets desktop apps register themselves without a form. [[F1]](#sources) Birdsong does not do that yet, and the IMAP and SMTP scopes for it are **(not confirmed)**.

## Sources

- G1: [Manage app audience](https://support.google.com/cloud/answer/15549945)
- G2: [When verification is not needed](https://support.google.com/cloud/answer/13464323)
- G3: [Get started with Google Auth Platform](https://support.google.com/cloud/answer/15544987)
- G4: [Manage OAuth clients](https://support.google.com/cloud/answer/15549257)
- G5: [OAuth 2.0 for desktop apps](https://developers.google.com/identity/protocols/oauth2/native-app)
- G6: [Refresh token expiration](https://developers.google.com/identity/protocols/oauth2#expiration)
- G7: [Restricted scope verification](https://developers.google.com/identity/protocols/oauth2/production-readiness/restricted-scope-verification)
- G8: [Brand verification](https://developers.google.com/identity/protocols/oauth2/production-readiness/brand-verification)
- G9: [Gmail API policy](https://developers.google.com/workspace/gmail/api/policy)
- G10: [Verification FAQ](https://support.google.com/cloud/answer/13463817)
- G11: [Security assessment](https://support.google.com/cloud/answer/13465431)
- M1: [Manage app consent policies](https://learn.microsoft.com/en-us/entra/identity/enterprise-apps/manage-app-consent-policies#microsoft-recommended-user-consent-policy)
- M2: [Register an app](https://learn.microsoft.com/en-us/entra/identity-platform/quickstart-register-app)
- M3: [Add a redirect URI](https://learn.microsoft.com/en-us/entra/identity-platform/how-to-add-redirect-uri)
- M4: [Redirect URI limits](https://learn.microsoft.com/en-us/entra/identity-platform/reply-url)
- M5: [Authorization code flow](https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-auth-code-flow), and the mail scopes: [OAuth for IMAP and SMTP](https://learn.microsoft.com/en-us/exchange/client-developer/legacy-protocols/how-to-authenticate-an-imap-pop-smtp-application-by-using-oauth)
- M6: [Grant admin consent](https://learn.microsoft.com/en-us/entra/identity/enterprise-apps/grant-admin-consent)
- M7: [SMTP AUTH in Exchange Online](https://learn.microsoft.com/en-us/exchange/clients-and-mobile-in-exchange-online/authenticated-client-smtp-submission)
- M8: [Publisher verification](https://learn.microsoft.com/en-us/entra/identity-platform/publisher-verification-overview)
- F1: [Fastmail developer docs](https://www.fastmail.com/dev/)
