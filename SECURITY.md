# Security policy

## Reporting a vulnerability

Please report security problems privately through GitHub's private vulnerability reporting:
open the repository's **Security** tab and choose **Report a vulnerability**
(<https://github.com/kutup-project/kutup-home-ai-gateway/security/advisories/new>).

Do not open a public issue or pull request for a vulnerability, and do not send it by e-mail.

A useful report says which version or commit is affected, what an attacker can do, and how
to reproduce it (a request, a configuration, a short script). You will get an answer in the
advisory thread; fixes are published together with the advisory.

## Supported versions

Only the latest commit on the default branch is supported. There are no maintenance branches.

## Scope

In scope: the gateway (`src/`), the admin UI (`web/`), the example configuration and the
systemd unit in `deploy/`.

Out of scope: the inference servers behind the gateway, the reverse proxy in front of it,
and findings that need an admin account of the gateway or root on its host. The gateway is
meant to run behind a TLS-terminating reverse proxy; see "Running it safely" in the README.
