# Security

Please report a vulnerability in private: open the repository's **Security** tab and choose **Report a vulnerability**. Do not open a public issue.

Include the output of `shibac version`, your platform, and the smallest program that shows the problem.

These count as vulnerabilities:

- safe shiba code that breaks memory safety
- a build script that escapes its sandbox
- a flaw in a bundled package, such as `tls`, `aead`, `argon2` or `http`

A compiler crash that does nothing worse is an ordinary bug, so an issue is fine.

Fixes go into the latest release only.
