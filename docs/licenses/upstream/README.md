# Upstream license files

These crates are in the release builds but publish no license file.
`scripts/check-licenses.py` puts the license files from each crate's repository
in `THIRD-PARTY-LICENSES` instead, which keeps their copyright lines. Each
folder has the files from the commit that the crate version was published
from, which the crate's `.cargo_vcs_info.json` names.

| Crate | Version | Repository | Commit |
|---|---|---|---|
| asn1-rs-impl | 0.2.0 | https://github.com/rusticata/asn1-rs | a20e5f7319c896737ad0f2557037817b91ad854f |
| base64-simd | 0.8.0 | https://github.com/Nugine/simd | d74c030d9dc4f3cae02146d1f497ff62726ef09a |
| p12-keystore | 0.3.1 | https://github.com/ancwrd1/p12-keystore | 59114f5048a1487866be55dc8cd2608cf4573bfa |
| vsimd | 0.8.0 | https://github.com/Nugine/simd | d74c030d9dc4f3cae02146d1f497ff62726ef09a |
| yasna | 0.5.2 | https://github.com/qnighy/yasna.rs | b7e65f9a4c317494cce2d18ea02b3d6eaaea7985 |

p12-keystore's repository has no license file at that commit. Its folder has
only a README, and it gets the `docs/licenses/` texts of the licenses it
declares.

When a new crate in the release builds publishes no license file, the check
fails until it has a folder here. Copy the license files from its repository
at the commit in its `.cargo_vcs_info.json`, or add a README that says there
are none. When a crate starts publishing its license file, or leaves the
release builds, the check asks you to remove its folder.
