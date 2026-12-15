# Security Policy

## Supported Versions

Security fixes are applied to the latest minor release on the `main` branch.

| Version | Supported |
|---|---|
| `0.1.x` | Yes |

## Scope

SnipMux parses untrusted binary container headers (MP4/ISOBMFF, MKV/EBML) in pure safe Rust and invokes local `ffmpeg`/`ffprobe` binaries with user-selected file paths. Security issues of particular interest include:

- Panic, out-of-memory, or infinite-loop denial-of-service bugs triggered by crafted MP4/MKV container files in `media-core`
- Command-line argument injection or concat manifest escaping bypasses in `media-engine`
- Unsafe path handling or unintended file overwrite during lossless export

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for suspected security vulnerabilities.

Instead, report privately via **GitHub Security Advisories** (`Security` -> `Advisories` -> `Report a vulnerability` on this repository). Include:

1. A clear description of the issue and affected crate/file
2. Minimal reproduction steps (or a small crafted sample file / hex dump)
3. Expected vs. observed behavior

We aim to acknowledge reports within 72 hours and coordinate a fix before public disclosure.
