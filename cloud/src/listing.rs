pub const BASE: &str = "https://brand.naver.com/";

#[derive(serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    In,
    Out,
    Unknown,
}

impl State {
    pub fn code(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
            Self::Unknown => "unknown",
        }
    }
}

pub fn clean(input: &str, max: usize) -> Option<&str> {
    let s = input.trim();
    (!s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)).then_some(s)
}

pub fn invite(input: &str) -> Option<String> {
    let s = clean(input, 254)?;
    let (local, domain) = s.split_once('@')?;
    (!local.is_empty()
        && local.len() <= 64
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        && domain.contains('.')
        && domain.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }))
    .then(|| s.to_ascii_lowercase())
}

pub fn valid_id(id: &str) -> bool {
    (1..=18).contains(&id.len()) && !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit())
}

pub fn product(raw: &str) -> Option<(&str, &str)> {
    let path = raw.trim().split(['?', '#']).next()?;
    let path = path
        .strip_prefix(BASE)
        .or_else(|| path.strip_prefix("https://m.brand.naver.com/"))?;
    let (slug, id) = path
        .strip_suffix('/')
        .unwrap_or(path)
        .split_once("/products/")?;
    let safe = (1..=80).contains(&slug.len())
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    (safe && valid_id(id)).then_some((slug, id))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restricts_private_fields_and_invite_addresses() {
        assert_eq!(
            invite(" Test+1@Example.COM ").as_deref(),
            Some("test+1@example.com")
        );
        for bad in [
            "a@@example.com",
            "@x.com",
            "user@",
            "a@b..c",
            "a b@c.kr",
            "a@b.kr,xx@yy.zz",
        ] {
            assert_eq!(invite(bad), None);
        }
        assert_eq!(clean("  검정 / 270 ", 8), Some("검정 / 270"));
        assert_eq!(clean(" ", 8), None);
        assert_eq!(clean("123456789", 8), None);
        assert_eq!(clean("a\nb", 8), None);
    }
    #[test]
    fn rejects_unrecognized_reports() {
        for s in ["in", "out", "unknown"] {
            assert_eq!(
                serde_json::from_value::<State>(serde_json::json!(s))
                    .unwrap()
                    .code(),
                s
            );
        }
        assert!(serde_json::from_str::<State>("true").is_err());
    }
    #[test]
    fn accepts_only_unambiguous_brand_store_products() {
        for url in [
            "https://brand.naver.com/aa-b_2/products/42",
            " https://m.brand.naver.com/aa-b_2/products/42/?a=x#f ",
        ] {
            assert_eq!(product(url), Some(("aa-b_2", "42")));
        }
        for bad in [
            "",
            "0",
            "03",
            "7//",
            "%37",
            "42/..",
            "42/1",
            "1234567890123456789",
            "-1",
        ] {
            assert!(product(&format!("{BASE}demo/products/{bad}")).is_none());
        }
        for bad in [
            "https://brand.naver.com/../products/42",
            "https://brand.naver.com@other.com/a/products/1",
            "http://brand.naver.com/a/products/1",
            "https://example.com/1",
        ] {
            assert!(product(bad).is_none());
        }
    }
}
