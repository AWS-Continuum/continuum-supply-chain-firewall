// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Package URLs, which cscf uses as its external package identity.
//!
//! A [Package URL][purl] is an ecosystem-independent external identifier such
//! as `pkg:npm/express@4.18.2` or `pkg:pypi/requests@2.31.0`. Package-manager
//! adapters construct pURLs from their own resolved artifact formats; this
//! module deliberately knows nothing about npm, pip, or any other manager.
//!
//! [purl]: https://github.com/package-url/purl-spec

/// An exact Package URL ready for a verdict lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Purl(String);

impl Purl {
    /// Wrap an already-formed pURL.
    ///
    /// The caller is responsible for applying the package-url specification for
    /// its ecosystem.
    pub fn from_raw(purl: impl Into<String>) -> Purl {
        Purl(purl.into())
    }

    /// Return the pURL as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The package type of this pURL, i.e. the `<type>` in `pkg:<type>/...`
    /// (`npm`, `pypi`, `cargo`, …), or `None` if the string is not a
    /// well-formed pURL with a `pkg:` scheme and a type segment.
    pub fn package_type(&self) -> Option<&str> {
        let rest = self.0.strip_prefix("pkg:")?;
        let (package_type, remainder) = rest.split_once('/')?;
        if package_type.is_empty() || remainder.is_empty() {
            return None;
        }
        Some(package_type)
    }
}

impl std::fmt::Display for Purl {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_an_external_purl() {
        let purl = Purl::from_raw("pkg:generic/example@1.2.3");
        assert_eq!(purl.as_str(), "pkg:generic/example@1.2.3");
        assert_eq!(purl.to_string(), purl.as_str());
    }

    #[test]
    fn package_type_extracts_the_type_segment() {
        assert_eq!(
            Purl::from_raw("pkg:npm/left-pad@1.3.0").package_type(),
            Some("npm")
        );
        assert_eq!(
            Purl::from_raw("pkg:pypi/requests@2.31.0").package_type(),
            Some("pypi")
        );
        // Scoped npm packages keep the type before the first slash.
        assert_eq!(
            Purl::from_raw("pkg:npm/%40angular/core@17.0.0").package_type(),
            Some("npm")
        );
    }

    #[test]
    fn package_type_is_none_for_a_malformed_purl() {
        assert_eq!(Purl::from_raw("not-a-purl").package_type(), None);
        assert_eq!(Purl::from_raw("pkg:npm").package_type(), None);
        assert_eq!(Purl::from_raw("pkg:/name@1").package_type(), None);
    }
}
