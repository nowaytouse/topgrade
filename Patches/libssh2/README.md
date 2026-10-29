# libssh2 stable security patch sources

These six files are exact, unmodified copies of
[Homebrew/core at `51e1d0035c9978161739e4e5f9b44b16d6627083`](https://github.com/Homebrew/homebrew-core/tree/51e1d0035c9978161739e4e5f9b44b16d6627083/Patches/libssh2).
The existing stable `libssh2` formula already referenced these relative paths, but
the companion files were missing from this tap. HEAD uses upstream master and
does not apply the stable security patches.

| File | SHA-256 |
| --- | --- |
| `CVE-2025-15661.patch` | `7fbbb58149ea7e2df234f491d3ee1e7ce8416c8405b0dad0048ea6bbe5ffb5b9` |
| `CVE-2026-55200.patch` | `db9015ee5cbe95ea0861131109cc29e3cb408a4789d497c1c8812e86873533ac` |
| `CVE-2026-58050.patch` | `052bd73ea87ddcbb473131e2a52bd3523de065a2201051878c1259230ed3bb7f` |
| `CVE-2026-66032.patch` | `d46ed49ff9cf311306deae102fca3b8fd6bd649d43c3d794cc29be6ebb523e0a` |
| `CVE-2026-66034.patch` | `4f4eac78ba3ecb7cd43f19e9fe23b1586caf73372a3d6a325f048098fa53b3dd` |
| `CVE-2026-66035.patch` | `c5ff4520b0815006e3ee925eea9a0cc97ae4f5b93b70183f99428f2e9845ccca` |

Homebrew/core distributes these patch files under its BSD 2-Clause license;
the retained notice is in `LICENSE.homebrew.txt`. Patch author metadata and
libssh2 copyright context remain unmodified. The patched upstream libssh2 source
retains its own BSD 3-Clause `COPYING` file; this import does not change that license.

When reviewing a later stable release, verify which security fixes are already
upstream before removing or replacing the formula's matching patch blocks.
