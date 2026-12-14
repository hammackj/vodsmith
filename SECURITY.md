# Security policy

## Supported versions

VODsmith has no releases yet. Security fixes go into the `master` branch.

## Reporting a vulnerability

Please **do not report security problems in public issues or pull
requests.** Report them privately instead:

- Email jacob.hammack@hammackj.com, or
- use GitHub's private vulnerability reporting: the **Report a
  vulnerability** button under the repository's **Security** tab
  (<https://github.com/hammackj/vodsmith/security>).

Include what you found, how to reproduce it, and what an attacker could do
with it. You should get an answer within a week. Once a fix is available,
the issue can be disclosed, with credit to you if you want it.

## Scope

Things that matter most in VODsmith:

- The local HTTP API and MCP server: they listen on `127.0.0.1` only and
  require the per-session token in `.vodsmith/api-token`. A way to reach or
  drive them without the token, from another user or from a web page, is a
  vulnerability.
- Files VODsmith reads from untrusted sources: project files, recordings, game
  logs, YouTube member CSV exports and Krita templates.
- Stored credentials: the YouTube OAuth tokens and the optional Nox token in
  VODsmith's config directory.

Anyone who can already run code as your user, or read your `.vodsmith/`
folder, is outside the threat model.
