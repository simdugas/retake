# Security policy

Retake sits between your tests and an LLM provider, sees API traffic, and writes it to files
that are often committed to repositories. Security reports are taken seriously.

## Reporting a vulnerability

Please **do not open a public issue** for a security problem.

Report it privately through GitHub's
[private vulnerability reporting](https://github.com/simdugas/retake/security/advisories/new)
for this repository. Include:

- the Retake version (`retake --version`) and platform;
- what an attacker can do, and the conditions it needs;
- steps to reproduce, ideally with a minimal take file or test (with any real secret
  replaced).

You should get an acknowledgement within a few days. Once a fix is ready, it is released
and the advisory is published with credit, unless you prefer to stay anonymous.

## What is in scope

Retake makes specific promises, and a way to break any of them is a vulnerability:

- **Redaction:** a secret matching a configured or built-in pattern reaches disk (a take,
  a `.partial` file, a blob, `_resource.take`), including when split across stream events.
- **Unscannable content:** content Retake cannot scan is written without
  `--allow-unscanned`.
- **Headers:** an authentication header, cookie or other header outside the allow-list is
  recorded.
- **Credentials:** the control-protocol token or a provider credential leaks into a take,
  log output or an upstream request where it does not belong.
- **`retake reap`:** it deletes anything other than resources listed in `resource` records,
  or acts without confirmation.
- **The local proxy:** it can be used by another process or user on the machine beyond what
  the control-protocol token allows.

Bugs in matching, replay or reporting that do not cross one of these lines are ordinary bugs:
please open a normal issue.

## Supported versions

Before 1.0, only the latest release receives security fixes.
