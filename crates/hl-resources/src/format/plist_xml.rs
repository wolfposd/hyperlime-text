use crate::{Error, Result};
use serde_json::{Map, Number, Value};

/// Parses an XML property list into a [`Value`].
///
/// Dicts become objects (order preserved), arrays arrays, `integer`/`real`
/// numbers, `true`/`false` booleans. `data` becomes a base64 string and
/// `date` an RFC 3339 string.
pub fn parse_plist(text: &str) -> Result<Value> {
    let text = expand_cdata(super::strip_bom(text));
    let v = plist::Value::from_reader_xml(std::io::Cursor::new(text.as_bytes())).map_err(|e| {
        Error::Parse {
            format: "plist",
            line: 0,
            column: 0,
            message: e.to_string(),
        }
    })?;
    Ok(convert(v))
}

/// Rewrites `<![CDATA[...]]>` sections as escaped text, which the plist
/// reader would otherwise drop.
fn expand_cdata(text: &str) -> std::borrow::Cow<'_, str> {
    const OPEN: &str = "<![CDATA[";
    if !text.contains(OPEN) {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(OPEN) {
        out.push_str(&rest[..i]);
        let body = &rest[i + OPEN.len()..];
        let end = body.find("]]>").unwrap_or(body.len());
        for c in body[..end].chars() {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                c => out.push(c),
            }
        }
        rest = body.get(end + 3..).unwrap_or("");
    }
    out.push_str(rest);
    out.into()
}

fn convert(v: plist::Value) -> Value {
    match v {
        plist::Value::Array(a) => Value::Array(a.into_iter().map(convert).collect()),
        plist::Value::Dictionary(d) => {
            let mut m = Map::new();
            for (k, v) in d {
                m.insert(k, convert(v));
            }
            Value::Object(m)
        }
        plist::Value::Boolean(b) => Value::Bool(b),
        plist::Value::Data(d) => Value::String(base64(&d)),
        plist::Value::Date(d) => Value::String(d.to_xml_format()),
        plist::Value::Real(r) => Number::from_f64(r).map_or(Value::Null, Value::Number),
        plist::Value::Integer(i) => {
            if let Some(s) = i.as_signed() {
                Value::from(s)
            } else if let Some(u) = i.as_unsigned() {
                Value::from(u)
            } else {
                Value::Null
            }
        }
        plist::Value::String(s) => Value::String(s),
        plist::Value::Uid(u) => Value::from(u.get()),
        _ => Value::Null,
    }
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for ch in data.chunks(3) {
        let n = ch
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, &b)| a | (u32::from(b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= ch.len() {
                s.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cdata_sections_are_text() {
        let v = parse_plist(
            "<plist version=\"1.0\"><dict><key>scope</key>\
             <string><![CDATA[source.as & <x>]]></string></dict></plist>",
        )
        .unwrap();
        assert_eq!(v, json!({"scope": "source.as & <x>"}));
    }

    const THEME: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>name</key><string>Test &amp; Co</string>
  <key>settings</key>
  <array>
    <dict><key>settings</key><dict><key>background</key><string>#112233</string></dict></dict>
    <dict><key>scope</key><string>comment</string></dict>
  </array>
  <key>n</key><integer>-3</integer>
  <key>r</key><real>1.5</real>
  <key>t</key><true/>
  <key>f</key><false/>
  <key>d</key><data>aGk=</data>
</dict>
</plist>"#;

    #[test]
    fn parses_dict() {
        let v = parse_plist(THEME).unwrap();
        assert_eq!(v["name"], "Test & Co");
        assert_eq!(v["settings"][0]["settings"]["background"], "#112233");
        assert_eq!(v["n"], json!(-3));
        assert_eq!(v["r"], json!(1.5));
        assert_eq!(v["t"], json!(true));
        assert_eq!(v["f"], json!(false));
        assert_eq!(v["d"], "aGk=");
        let keys: Vec<_> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["name", "settings", "n", "r", "t", "f", "d"]);
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_plist("<plist><dict>").is_err());
    }
}
