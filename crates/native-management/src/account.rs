//! Validation of human login credentials. Device credentials use the management protocol.

pub const EMAIL_MAX_BYTES: usize = 64;

/// Handy Desk Server accepts dot-separated lowercase ASCII letters/digits on each side of the at sign.
#[must_use]
pub fn valid_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    let valid_labels = |part: &str| {
        part.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
    };
    email.len() <= EMAIL_MAX_BYTES
        && domain.contains('.')
        && valid_labels(local)
        && valid_labels(domain)
}

#[must_use]
pub fn valid_password(password: &str) -> bool {
    (12..=1024).contains(&password.len()) && password.bytes().all(|byte| byte.is_ascii_graphic())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_complete_email_addresses_without_normalizing_input() {
        for valid in ["a@b.c", "m1.n2@host3.example", "0@0.0", "user@a.b.c"] {
            assert!(valid_email(valid), "{valid}");
        }
        for invalid in [
            "",
            "user",
            "a@localhost",
            "@b.c",
            "a@.b",
            "a@b.",
            "a@@b.c",
            ".a@b.c",
            "a.@b.c",
            "a..b@c.d",
            "a@b..c",
            "A@b.c",
            "a@B.c",
            " a@b.c",
            "a@b.c ",
            "a+b@c.d",
            "a_b@c.d",
            "a@b-c.d",
            "用@b.c",
            "a@ｂ.c",
            "a@b.c\n",
            "a\0b@c.d",
        ] {
            assert!(!valid_email(invalid), "{invalid:?}");
        }
        assert!(valid_email(&format!("{}@b.c", "a".repeat(60))));
        assert!(!valid_email(&format!("{}@b.c", "a".repeat(61))));
    }

    #[test]
    fn accepts_any_printable_ascii_nonspace_password_within_the_original_limits() {
        for b in b'!'..=b'~' {
            let password = char::from(b).to_string().repeat(12);
            assert!(valid_password(&password));
        }
        assert!(valid_password(&"9".repeat(1024)));
        for invalid in [
            "",
            "short",
            "abCD1234567",
            "before space",
            " badpassword",
            "badpassword ",
            "tab\tpassword",
            "line\npassword",
            "bad\0password",
            "bad\x7fpassword",
            "１２３４５６",
            "abcxyz12345\u{00a0}",
        ] {
            assert!(!valid_password(invalid));
        }
        assert!(!valid_password(&"0".repeat(1025)));
    }
}
