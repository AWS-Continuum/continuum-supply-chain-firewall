# Changelog

All notable changes to `cscf` are listed here, newest first.

## [1.0.2] - December 15th 2026

### Features

- Download `cscf` for your platform from GitHub Releases. Each download comes with a SHA-256 checksum and build provenance you can verify (#43).

### Improvements

- `cscf`'s local proxy now accepts post-quantum key exchange (X25519MLKEM768) from package managers that support it (#38).
- `cscf` now calls the decision service through the AWS SDK for Rust. Error messages show the service's error names, such as `AccessDeniedException` (#36).
- Updated dependencies (#38, #39, #41, #45, #47).

## [1.0.1] - December 1st 2026

- The same as 1.0.0, on npm, PyPI, crates.io and RubyGems. 1.0.0 is on PyPI only.

## [1.0.0] - December 1st 2026

- First stable release. `cscf` checks every package that npm, pip, Cargo, RubyGems, Go modules, Maven and NuGet (Linux only) download, and blocks the ones the AWS supply chain decision service denies.

## [0.9.0] - December 1st 2026

- Initial release, with the same features as 1.0.0.
