use crate::{Error, Result};
use serde_json::{Map, Number, Value};
use yaml_rust2::{Yaml, YamlLoader};

/// Parses YAML (as used by `.sublime-syntax`) into a [`Value`].
///
/// Only the first document is returned (`Null` if the text is empty). The
/// `%YAML` directive and `---` marker are accepted. Mapping order is kept;
/// non-string keys are converted to their string form. Scalars follow the
/// YAML 1.2 core schema (so `yes`/`no` are strings, `true`/`false` booleans).
pub fn parse_yaml(text: &str) -> Result<Value> {
    let text = super::strip_bom(text);
    let docs = YamlLoader::load_from_str(text).map_err(|e| {
        let m = e.marker();
        Error::Parse {
            format: "yaml",
            line: m.line(),
            column: m.col() + 1,
            message: e.info().to_owned(),
        }
    })?;
    docs.into_iter()
        .next()
        .map_or(Ok(Value::Null), |d| convert(&d))
}

fn bad(msg: &str) -> Error {
    Error::Parse {
        format: "yaml",
        line: 0,
        column: 0,
        message: msg.to_owned(),
    }
}

fn key_string(y: &Yaml) -> Result<String> {
    Ok(match y {
        Yaml::String(s) | Yaml::Real(s) => s.clone(),
        Yaml::Integer(i) => i.to_string(),
        Yaml::Boolean(b) => b.to_string(),
        Yaml::Null => "null".to_owned(),
        _ => return Err(bad("unsupported mapping key")),
    })
}

fn convert(y: &Yaml) -> Result<Value> {
    Ok(match y {
        Yaml::Real(s) => match s.parse::<f64>().ok().and_then(Number::from_f64) {
            Some(n) => Value::Number(n),
            None => Value::String(s.clone()),
        },
        Yaml::Integer(i) => Value::from(*i),
        Yaml::String(s) => Value::String(s.clone()),
        Yaml::Boolean(b) => Value::Bool(*b),
        Yaml::Array(a) => Value::Array(a.iter().map(convert).collect::<Result<_>>()?),
        Yaml::Hash(h) => {
            let mut m = Map::new();
            for (k, v) in h {
                m.insert(key_string(k)?, convert(v)?);
            }
            Value::Object(m)
        }
        Yaml::Null => Value::Null,
        _ => return Err(bad("unsupported YAML node")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn syntax_like_document() {
        let v = parse_yaml(
            "%YAML 1.2\n---\nname: Test\nfile_extensions: [t, tt]\nscope: source.t\nversion: 2\ncontexts:\n  main:\n    - match: '\\bfoo\\b'\n      scope: keyword.foo\n      push: [a, b]\n    - include: other\n  other: []\nflag: true\nratio: 0.5\nnothing: ~\n",
        )
        .unwrap();
        assert_eq!(v["name"], "Test");
        assert_eq!(v["version"], json!(2));
        assert_eq!(v["ratio"], json!(0.5));
        assert_eq!(v["flag"], json!(true));
        assert!(v["nothing"].is_null());
        assert_eq!(v["file_extensions"], json!(["t", "tt"]));
        assert_eq!(v["contexts"]["main"][0]["match"], "\\bfoo\\b");
        assert_eq!(v["contexts"]["main"][0]["push"], json!(["a", "b"]));
        let keys: Vec<_> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "name",
                "file_extensions",
                "scope",
                "version",
                "contexts",
                "flag",
                "ratio",
                "nothing"
            ]
        );
    }

    #[test]
    fn error_position() {
        match parse_yaml("a: [1, 2\nb: 3\n").unwrap_err() {
            Error::Parse {
                format: "yaml",
                line,
                ..
            } => assert!(line >= 1),
            e => panic!("{e}"),
        }
    }

    #[test]
    fn empty_is_null() {
        assert!(parse_yaml("").unwrap().is_null());
    }
}
