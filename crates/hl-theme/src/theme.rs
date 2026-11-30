//! Parsing `.sublime-theme` files into a [`Theme`] (rules + variables).

use serde_json::{Map, Value};

/// Why a theme could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum ThemeError {
    /// The text is not valid JSON (with comments).
    #[error("invalid theme JSON: {0}")]
    Json(String),
    /// The JSON has the wrong shape.
    #[error("invalid theme: {0}")]
    Shape(String),
    /// `extends` names a theme the loader could not provide.
    #[error("cannot load parent theme '{0}'")]
    MissingParent(String),
    /// `extends` chain is cyclic or absurdly deep.
    #[error("theme 'extends' chain too deep (cycle?) at '{0}'")]
    TooDeep(String),
}

/// One condition on an attribute: `"hover"` requires it, `"!hover"` forbids it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cond {
    pub name: String,
    pub negated: bool,
}

impl Cond {
    fn parse(s: &str) -> Cond {
        match s.strip_prefix('!') {
            Some(n) => Cond {
                name: n.trim().to_string(),
                negated: true,
            },
            None => Cond {
                name: s.trim().to_string(),
                negated: false,
            },
        }
    }
}

/// An ancestor condition (`parents` entry).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ParentCond {
    pub class: Option<String>,
    pub attributes: Vec<Cond>,
}

/// One rule of a theme.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rule {
    pub(crate) class: Option<String>,
    pub(crate) attributes: Vec<Cond>,
    pub(crate) parents: Vec<ParentCond>,
    pub(crate) settings: Vec<Cond>,
    pub(crate) platforms: Vec<String>,
    /// Properties in file order (raw, unresolved values).
    pub(crate) props: Vec<(String, Value)>,
}

impl Rule {
    /// The element class this rule applies to (`None` = every element).
    pub fn class(&self) -> Option<&str> {
        self.class.as_deref()
    }

    /// The raw property map (unresolved variables), in file order.
    pub fn properties(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.props.iter().map(|(k, v)| (k.as_str(), v))
    }
}

/// A parsed `.sublime-theme`, with any `extends` parents already merged in
/// (parent rules first).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Theme {
    pub(crate) rules: Vec<Rule>,
    pub(crate) variables: Map<String, Value>,
}

const MAX_EXTENDS: usize = 8;

impl Theme {
    /// Parse a theme that does not use `extends`.
    pub fn parse(text: &str) -> Result<Theme, ThemeError> {
        Self::parse_with(text, &mut |_| None)
    }

    /// Parse a theme; `extends` names are resolved through `loader`, which
    /// receives the name exactly as written (e.g. `"Default.sublime-theme"` or
    /// `"Packages/Theme - Default/Default.sublime-theme"`) and returns the
    /// file's text.
    pub fn parse_with(
        text: &str,
        loader: &mut dyn FnMut(&str) -> Option<String>,
    ) -> Result<Theme, ThemeError> {
        parse_depth(text, loader, 0, "<root>")
    }

    /// The rules, parents' first, in application order.
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// The variables (a child's override its parents').
    pub fn variables(&self) -> &Map<String, Value> {
        &self.variables
    }
}

fn parse_depth(
    text: &str,
    loader: &mut dyn FnMut(&str) -> Option<String>,
    depth: usize,
    name: &str,
) -> Result<Theme, ThemeError> {
    if depth > MAX_EXTENDS {
        return Err(ThemeError::TooDeep(name.to_string()));
    }
    let value =
        hl_resources::format::parse_json(text).map_err(|e| ThemeError::Json(e.to_string()))?;
    let (rules_v, vars_v, extends) = match value {
        Value::Array(a) => (a, None, None),
        Value::Object(mut o) => {
            let rules = match o.remove("rules") {
                Some(Value::Array(a)) => a,
                None => Vec::new(),
                Some(_) => return Err(ThemeError::Shape("'rules' must be an array".into())),
            };
            let vars = match o.remove("variables") {
                Some(Value::Object(m)) => Some(m),
                None => None,
                Some(_) => return Err(ThemeError::Shape("'variables' must be an object".into())),
            };
            let ext = match o.remove("extends") {
                Some(Value::String(s)) => Some(s),
                None => None,
                Some(_) => return Err(ThemeError::Shape("'extends' must be a string".into())),
            };
            (rules, vars, ext)
        }
        _ => {
            return Err(ThemeError::Shape(
                "top level must be an object or an array of rules".into(),
            ));
        }
    };

    let mut theme = match extends {
        Some(parent) => {
            let src = loader(&parent).ok_or_else(|| ThemeError::MissingParent(parent.clone()))?;
            parse_depth(&src, loader, depth + 1, &parent)?
        }
        None => Theme::default(),
    };
    if let Some(vars) = vars_v {
        for (k, v) in vars {
            theme.variables.insert(k, v);
        }
    }
    for r in &rules_v {
        theme.rules.push(parse_rule(r)?);
    }
    Ok(theme)
}

fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        Value::String(s) => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn conds(v: &Value) -> Vec<Cond> {
    strings(v).iter().map(|s| Cond::parse(s)).collect()
}

fn parse_rule(v: &Value) -> Result<Rule, ThemeError> {
    let Value::Object(o) = v else {
        return Err(ThemeError::Shape("a rule must be an object".into()));
    };
    let mut rule = Rule::default();
    for (k, val) in o {
        match k.as_str() {
            "class" => rule.class = val.as_str().map(str::to_string),
            "attributes" => rule.attributes = conds(val),
            "settings" => rule.settings = conds(val),
            "platforms" | "platform" => {
                rule.platforms = strings(val).iter().map(|s| s.to_lowercase()).collect();
            }
            "parents" => {
                let Value::Array(a) = val else {
                    return Err(ThemeError::Shape("'parents' must be an array".into()));
                };
                for p in a {
                    let Value::Object(po) = p else {
                        return Err(ThemeError::Shape("a parent must be an object".into()));
                    };
                    rule.parents.push(ParentCond {
                        class: po.get("class").and_then(Value::as_str).map(str::to_string),
                        attributes: po.get("attributes").map(conds).unwrap_or_default(),
                    });
                }
            }
            "comment" => {}
            // `color` is an alias for `fg`.
            "color" => rule.props.push(("fg".into(), val.clone())),
            _ => rule.props.push((k.clone(), val.clone())),
        }
    }
    Ok(rule)
}
