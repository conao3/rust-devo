use std::iter::Peekable;
use std::str::Chars;

use anyhow::{bail, ensure, Result};

#[derive(Debug)]
pub(crate) struct Template(Vec<Part>);

#[derive(Debug)]
enum Part {
    Literal(String),
    Variable(String, Expansion),
}

#[derive(Debug)]
enum Expansion {
    Value,
    Default(Template),
    Alternate(Template),
}

impl Template {
    pub(crate) fn parse(input: &str) -> Result<Self> {
        ensure!(
            !input.chars().any(char::is_control),
            "session template must not contain control characters"
        );
        parse_parts(&mut input.chars().peekable(), 0)
    }

    pub(crate) fn resolve(&self, lookup: &impl Fn(&str) -> String) -> String {
        let mut out = String::new();
        for part in &self.0 {
            match part {
                Part::Literal(text) => out.push_str(text),
                Part::Variable(name, expansion) => {
                    let value = lookup(name);
                    match expansion {
                        Expansion::Value => out.push_str(&value),
                        Expansion::Default(word) if value.is_empty() => {
                            out.push_str(&word.resolve(lookup));
                        }
                        Expansion::Default(_) => out.push_str(&value),
                        Expansion::Alternate(word) if !value.is_empty() => {
                            out.push_str(&word.resolve(lookup));
                        }
                        Expansion::Alternate(_) => {}
                    }
                }
            }
        }
        out
    }

    pub(crate) fn shell_word(&self) -> String {
        let mut out = String::from("\"");
        self.push_shell_content(&mut out);
        out.push('"');
        out
    }

    // Emit only documented parameter expansions. Everything else is literal
    // inside the surrounding double quotes, including dollars from the YAML.
    fn push_shell_content(&self, out: &mut String) {
        for part in &self.0 {
            match part {
                Part::Literal(text) => {
                    for c in text.chars() {
                        if matches!(c, '"' | '\\' | '$' | '\x60') {
                            out.push('\\');
                        }
                        out.push(c);
                    }
                }
                Part::Variable(name, expansion) => {
                    out.push_str("${");
                    out.push_str(name);
                    match expansion {
                        Expansion::Value => out.push('-'),
                        Expansion::Default(word) => {
                            out.push_str(":-");
                            word.push_shell_content(out);
                        }
                        Expansion::Alternate(word) => {
                            out.push_str(":+");
                            word.push_shell_content(out);
                        }
                    }
                    out.push('}');
                }
            }
        }
    }
}

fn parse_parts(chars: &mut Peekable<Chars<'_>>, depth: usize) -> Result<Template> {
    ensure!(
        depth <= 64,
        "too many nested expansions in session template"
    );
    let mut parts = Vec::new();
    let mut literal = String::new();
    let mut closed = false;

    while let Some(c) = chars.next() {
        if c == '}' && depth != 0 {
            closed = true;
            break;
        }
        if c != '$' {
            literal.push(c);
            continue;
        }
        let braced = chars.next_if_eq(&'{').is_some();
        let name: String =
            std::iter::from_fn(|| chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '_'))
                .collect();
        if !braced && name.is_empty() {
            literal.push('$');
            continue;
        }
        ensure!(
            name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'),
            "invalid variable name in session template: {name:?}"
        );
        let expansion = if braced {
            match (chars.next(), chars.peek().copied()) {
                (Some('}'), _) => Expansion::Value,
                (Some(':'), Some('-')) => {
                    chars.next();
                    Expansion::Default(parse_parts(chars, depth + 1)?)
                }
                (Some(':'), Some('+')) => {
                    chars.next();
                    Expansion::Alternate(parse_parts(chars, depth + 1)?)
                }
                (None, _) => bail!("unterminated expansion for {name} in session template"),
                _ => bail!("unsupported expansion for {name} in session template (expected ${{VAR}}, ${{VAR:-default}}, or ${{VAR:+alternate}})"),
            }
        } else {
            Expansion::Value
        };
        if !literal.is_empty() {
            parts.push(Part::Literal(std::mem::take(&mut literal)));
        }
        parts.push(Part::Variable(name, expansion));
    }
    ensure!(
        depth == 0 || closed,
        "unterminated expansion in session template"
    );
    if !literal.is_empty() {
        parts.push(Part::Literal(literal));
    }
    Ok(Template(parts))
}
