# Security policy

## Reporting a vulnerability

Please **do not open a public issue** for security problems. Use GitHub's private vulnerability reporting instead: the repository's **Security** tab › **Report a vulnerability**.

Include what you can: the affected version or commit, steps to reproduce, and the impact you expect. You should get a first answer within a week. Once a fix is released, you will be credited in the release notes unless you prefer otherwise.

## Supported versions

Rankd is pre-1.0: only the latest release (and `main`) receives security fixes.

## Hardening notes for self-hosters

- Run Rankd behind a reverse proxy that terminates TLS, and set `TRUSTED_PROXIES` to that proxy only.
- Keep `.env` and `data/` readable by the Rankd user only. `RANKD_SECRET_KEY` encrypts 2FA secrets: back it up separately from the database backups.
- Leave `ALLOW_SIGNUP=false` unless the instance is meant to be open, and enable "enforce 2FA" in the admin settings.
