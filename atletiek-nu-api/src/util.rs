use regex::Regex;

const REGEX_CLEAN_HTML: &'static str = "<(.|\n)*?>";

/// Removes everything except the plaintext from the html
#[allow(dead_code)]
pub fn clean_html_re(html: &str) -> String {
    let re = Regex::new(REGEX_CLEAN_HTML).unwrap();
    re.replace(html, "").to_string()
}

/// Keeps only the top-level plaintext
pub fn clean_html(html: &str) -> String {
    let mut res = String::new();

    let mut is_in_tag = false;
    let mut closing_tag = false;
    let mut tag_depth = 0;

    for c in html.chars() {
        match c {
            '<' => {
                is_in_tag = true;
            }
            '>' => {
                if closing_tag {
                    tag_depth -= 1;
                } else {
                    tag_depth += 1;
                }

                closing_tag = false;
                is_in_tag = false;
            }
            c => {
                if is_in_tag && c == '/' {
                    closing_tag = true;
                }

                if tag_depth == 0 && !is_in_tag {
                    res.push(c);
                }
            }
        }
    }

    res
}

pub fn round_float_to_digits(n: f32, digits: u32) -> f32 {
    let exp = 10.0f32.powi(digits as _);
    (n * exp).round() / exp
}

/// The longest entity this decoder recognises (`&#x1F600;` is 9 characters).
const MAX_ENTITY_LEN: usize = 10;

/// Named entities that survive into the mobile endpoints' text, plus the accents a
/// client will see for common Dutch, Belgian and French names. Numeric references
/// (`&#039;`, `&#x27;`) cover the rest.
const NAMED_ENTITIES: &[(&str, char)] = &[
    ("amp", '&'),
    ("apos", '\''),
    ("gt", '>'),
    ("lt", '<'),
    ("nbsp", '\u{a0}'),
    ("quot", '"'),
    ("agrave", 'à'),
    ("aring", 'å'),
    ("auml", 'ä'),
    ("aelig", 'æ'),
    ("ccedil", 'ç'),
    ("eacute", 'é'),
    ("egrave", 'è'),
    ("euml", 'ë'),
    ("iuml", 'ï'),
    ("ntilde", 'ñ'),
    ("oslash", 'ø'),
    ("ouml", 'ö'),
    ("szlig", 'ß'),
    ("uuml", 'ü'),
];

/// Decodes the HTML character references that are left in text scraped from the
/// mobile endpoints.
///
/// `athleteapp.php` renders its lists inside a `<script>` element, so the markup is
/// escaped twice: `&lt;` / `&gt;` are the tags (the registrations parser unescapes those
/// itself), and a name that PHP escaped once more arrives as `&#039;` after the browser
/// decodes the script text. `scraper` decodes character references in ordinary text
/// nodes, but not the ones that end up in a string this crate reads out of an
/// `inner_html()` and hands to a second parse — `"Bibi van &#039;t Veld"` in a
/// registration list is exactly that case.
///
/// Decoding happens once: `&amp;amp;` becomes `&amp;`, never `&`, so a decoded value can
/// be decoded again without changing. An unknown or unterminated reference is left
/// alone rather than dropped.
pub fn decode_html_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }

    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;

    while let Some(ampersand) = rest.find('&') {
        decoded.push_str(&rest[..ampersand]);

        let after_ampersand = &rest[ampersand + 1..];

        let reference = after_ampersand
            .find(';')
            .filter(|end| *end <= MAX_ENTITY_LEN)
            .and_then(|end| decode_entity(&after_ampersand[..end]).map(|c| (c, end)));

        match reference {
            Some((c, end)) => {
                decoded.push(c);
                rest = &after_ampersand[end + 1..];
            }
            None => {
                // Not a reference: keep the ampersand and continue behind it.
                decoded.push('&');
                rest = after_ampersand;
            }
        }
    }

    decoded.push_str(rest);
    decoded
}

fn decode_entity(entity: &str) -> Option<char> {
    if let Some(digits) = entity.strip_prefix('#') {
        let code = match digits.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => digits.parse::<u32>().ok()?,
        };

        return char::from_u32(code);
    }

    NAMED_ENTITIES
        .iter()
        .find(|(name, _)| *name == entity)
        .map(|(_, c)| *c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_apostrophe_that_breaks_registration_names() {
        // What the registration list actually yields: PHP escaped the name once, the
        // script wrapper escaped it again, and one decode leaves the reference behind.
        assert_eq!(
            decode_html_entities("Bibi van &#039;t Veld"),
            "Bibi van 't Veld"
        );
        assert_eq!(
            decode_html_entities("Quincy van &#039;t Hoff"),
            "Quincy van 't Hoff"
        );
    }

    #[test]
    fn decodes_named_numeric_and_hex_references() {
        assert_eq!(decode_html_entities("AV &amp; co"), "AV & co");
        assert_eq!(decode_html_entities("Chlo&eacute;"), "Chloé");
        assert_eq!(decode_html_entities("Chlo&#233;"), "Chloé");
        assert_eq!(decode_html_entities("Chlo&#xE9;"), "Chloé");
        assert_eq!(decode_html_entities("a&nbsp;b"), "a\u{a0}b");
        assert_eq!(decode_html_entities("&quot;quoted&quot;"), "\"quoted\"");
    }

    #[test]
    fn decodes_only_once() {
        // Double escaping is the norm on this endpoint, so `&amp;#039;` is one level.
        assert_eq!(decode_html_entities("&amp;amp;"), "&amp;");
        assert_eq!(decode_html_entities("&amp;#039;"), "&#039;");
    }

    #[test]
    fn leaves_unknown_and_unterminated_references_alone() {
        assert_eq!(decode_html_entities("&nope;"), "&nope;");
        assert_eq!(decode_html_entities("a & b"), "a & b");
        assert_eq!(decode_html_entities("trailing &"), "trailing &");
        assert_eq!(decode_html_entities("&#xZZ;"), "&#xZZ;");
        assert_eq!(decode_html_entities("a & b; c"), "a & b; c");
        // A semicolon far away is not an entity.
        assert_eq!(
            decode_html_entities("&and then a long stretch of text;"),
            "&and then a long stretch of text;"
        );
    }

    #[test]
    fn text_without_references_is_returned_unchanged() {
        assert_eq!(decode_html_entities("Prins Hendrik"), "Prins Hendrik");
        assert_eq!(decode_html_entities("AAV `36"), "AAV `36");
        assert_eq!(decode_html_entities(""), "");
    }
}