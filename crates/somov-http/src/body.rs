//! Request body storage with explicit sensitivity.

use std::fmt;

use zeroize::Zeroize;

/// A request body whose bytes are zeroized when the application-owned buffer is
/// dropped.
///
/// This protects SoMov-owned memory only. When [`SensitiveBody::into_vec`]
/// transfers the buffer to a transport, the transport (and its HTTP/TLS stack)
/// owns it and may free it without zeroization. See the crate security notes.
pub struct SensitiveBody {
    bytes: Option<Vec<u8>>,
}

impl SensitiveBody {
    /// Wraps an existing sensitive buffer.
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { bytes: Some(bytes) }
    }

    /// Creates an empty sensitive buffer with reserved capacity.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            bytes: Some(Vec::with_capacity(capacity)),
        }
    }

    /// Encodes pairs as `application/x-www-form-urlencoded` without an
    /// intermediate `String`.
    ///
    /// The buffer is preallocated to the worst-case encoded size so appending
    /// the form values does not reallocate and leave stale copies of a client
    /// secret in freed application memory.
    #[must_use]
    pub fn from_form_urlencoded(pairs: &[(&str, &str)]) -> Self {
        let capacity = pairs
            .iter()
            .map(|(key, value)| 3 * (key.len() + value.len()))
            .sum::<usize>()
            .saturating_add(pairs.len().saturating_mul(2));
        let mut body = Self::with_capacity(capacity);
        for (index, (key, value)) in pairs.iter().enumerate() {
            if index > 0 {
                body.push(b'&');
            }
            body.extend_encoded(key);
            body.push(b'=');
            body.extend_encoded(value);
        }
        body
    }

    /// Returns the body bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.as_deref().unwrap_or_default()
    }

    /// Returns the body length.
    #[must_use]
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }

    /// Returns true when the body is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.as_bytes().is_empty()
    }

    /// Transfers the buffer to a transport.
    ///
    /// The transport becomes responsible for the allocation. SoMov cannot
    /// guarantee zeroization after this transfer.
    #[must_use]
    pub fn into_vec(mut self) -> Vec<u8> {
        self.bytes.take().unwrap_or_default()
    }

    fn push(&mut self, byte: u8) {
        if let Some(bytes) = self.bytes.as_mut() {
            bytes.push(byte);
        }
    }

    fn extend_encoded(&mut self, value: &str) {
        if let Some(bytes) = self.bytes.as_mut() {
            for piece in url::form_urlencoded::byte_serialize(value.as_bytes()) {
                bytes.extend_from_slice(piece.as_bytes());
            }
        }
    }
}

impl Drop for SensitiveBody {
    fn drop(&mut self) {
        if let Some(bytes) = self.bytes.as_mut() {
            bytes.zeroize();
        }
    }
}

impl fmt::Debug for SensitiveBody {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SensitiveBody")
            .field("len", &self.len())
            .field("bytes", &"[REDACTED]")
            .finish()
    }
}

/// A request body that records whether it contains sensitive bytes.
///
/// `Debug` never prints body content for either variant.
pub enum HttpBody {
    /// Ordinary request body.
    Plain(Vec<u8>),
    /// Sensitive request body with zeroize-on-drop storage.
    Sensitive(SensitiveBody),
}

impl HttpBody {
    /// Creates an ordinary body.
    #[must_use]
    pub fn plain(body: impl Into<Vec<u8>>) -> Self {
        Self::Plain(body.into())
    }

    /// Creates a sensitive body.
    #[must_use]
    pub const fn sensitive(body: SensitiveBody) -> Self {
        Self::Sensitive(body)
    }

    /// Returns the body bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Plain(bytes) => bytes,
            Self::Sensitive(body) => body.as_bytes(),
        }
    }

    /// Returns the body length.
    #[must_use]
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }

    /// Returns true when the body is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.as_bytes().is_empty()
    }

    /// Returns true when the body is marked sensitive.
    #[must_use]
    pub const fn is_sensitive(&self) -> bool {
        matches!(self, Self::Sensitive(_))
    }

    /// Transfers body ownership to a transport.
    ///
    /// A sensitive body is zeroized only if this method is not called; after
    /// transfer, the networking stack owns the allocation.
    #[must_use]
    pub fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Plain(bytes) => bytes,
            Self::Sensitive(body) => body.into_vec(),
        }
    }
}

impl From<Vec<u8>> for HttpBody {
    fn from(value: Vec<u8>) -> Self {
        Self::Plain(value)
    }
}

impl From<SensitiveBody> for HttpBody {
    fn from(value: SensitiveBody) -> Self {
        Self::Sensitive(value)
    }
}

impl fmt::Debug for HttpBody {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpBody")
            .field("sensitive", &self.is_sensitive())
            .field("len", &self.len())
            .field("bytes", &"[REDACTED]")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::form_urlencoded_body;

    #[test]
    fn sensitive_body_debug_redacts_bytes() {
        let body = SensitiveBody::new(b"client_secret=super-secret".to_vec());
        let debug = format!("{body:?}");
        assert!(!debug.contains("super-secret"));
        assert!(!debug.contains("client_secret"));
        assert!(debug.contains("REDACTED"));
    }

    #[test]
    fn http_body_debug_redacts_both_variants() {
        for body in [
            HttpBody::plain(b"ordinary-secret-looking-value".to_vec()),
            HttpBody::sensitive(SensitiveBody::new(b"super-secret".to_vec())),
        ] {
            let debug = format!("{body:?}");
            assert!(!debug.contains("secret-looking-value"));
            assert!(!debug.contains("super-secret"));
            assert!(debug.contains("REDACTED"));
        }
    }

    #[test]
    fn sensitive_form_matches_plain_form_encoding() {
        let pairs = [
            ("grant_type", "client_credentials"),
            ("client_secret", "s3cr3t & value"),
            ("scope", "read write"),
            ("unicode", "café"),
            ("empty", ""),
        ];
        let sensitive = SensitiveBody::from_form_urlencoded(&pairs);
        assert_eq!(
            sensitive.as_bytes(),
            form_urlencoded_body(&pairs).as_slice()
        );
    }

    #[test]
    fn transfer_preserves_sensitive_bytes() {
        let body = SensitiveBody::from_form_urlencoded(&[("client_secret", "abc123")]);
        assert_eq!(body.into_vec(), b"client_secret=abc123".to_vec());
    }

    #[test]
    fn sensitivity_is_explicit() {
        assert!(HttpBody::sensitive(SensitiveBody::new(Vec::new())).is_sensitive());
        assert!(!HttpBody::plain(Vec::new()).is_sensitive());
    }
}
