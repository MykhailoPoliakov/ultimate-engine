//! Tokens and arithmetic. A line is split on spaces, except inside `"quotes"`
//! and `{expressions}`; a token starting with `#` begins a comment.

use std::collections::HashMap;

/// A word of a statement. Quoted text is never treated as a flag or comment.
#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub text: String,
    pub quoted: bool,
}

pub fn tokenize(line: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let mut current: Option<Token> = None;
    let mut quote = None;
    let mut depth = 0usize;
    for c in line.chars() {
        let word = || Token {
            text: String::new(),
            quoted: false,
        };
        match c {
            _ if quote == Some(c) => quote = None,
            _ if quote.is_some() => current.get_or_insert_with(word).text.push(c),
            '"' | '\'' => {
                quote = Some(c);
                current.get_or_insert_with(word).quoted = true;
            }
            '{' | '(' => {
                depth += 1;
                current.get_or_insert_with(word).text.push(c);
            }
            '}' | ')' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| format!("unbalanced '{c}'"))?;
                current.get_or_insert_with(word).text.push(c);
            }
            c if c.is_whitespace() && depth == 0 => tokens.extend(current.take()),
            '#' if current.is_none() => break,
            _ => current.get_or_insert_with(word).text.push(c),
        }
    }
    if quote.is_some() {
        return Err("unterminated quote".into());
    }
    if depth != 0 {
        return Err("unbalanced brackets".into());
    }
    tokens.extend(current);
    Ok(tokens)
}

/// Variables and a repeatable random stream.
#[derive(Clone, Debug)]
pub struct Scope {
    pub variables: HashMap<String, String>,
    pub seed: u64,
}

impl Default for Scope {
    fn default() -> Self {
        Self {
            variables: HashMap::new(),
            seed: 0x9e37_79b9_7f4a_7c15,
        }
    }
}

impl Scope {
    /// A number in 0..1 (splitmix64).
    pub fn random(&mut self) -> f32 {
        self.seed = self.seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
    }

    pub fn eval(&mut self, expression: &str) -> Result<f32, String> {
        let mut parser = Parser {
            chars: expression.chars().collect(),
            at: 0,
            scope: self,
            depth: 0,
        };
        let value = parser.sum()?;
        parser.skip_space();
        if parser.at != parser.chars.len() {
            return Err(format!("cannot understand '{expression}'"));
        }
        if !value.is_finite() {
            return Err(format!("'{expression}' is not a finite number"));
        }
        Ok(value)
    }

    /// Replaces `{expression}` and `$name` inside a token.
    pub fn expand(&mut self, text: &str) -> Result<String, String> {
        let mut out = String::new();
        let mut rest = text;
        while let Some(start) = rest.find(['{', '$']) {
            out.push_str(&rest[..start]);
            let tail = &rest[start..];
            if let Some(body) = tail.strip_prefix('{') {
                let mut depth = 1;
                let end = body
                    .char_indices()
                    .find(|&(_, c)| {
                        depth += i32::from(c == '{') - i32::from(c == '}');
                        depth == 0
                    })
                    .map(|(i, _)| i)
                    .ok_or("missing '}'")?;
                let value = self.eval(&body[..end])?;
                out.push_str(&number(value));
                rest = &body[end + 1..];
            } else {
                let word: String = tail[1..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                // `$leg_$i` style joins: drop `_suffixes` until a name matches.
                let mut name = word.as_str();
                let value = loop {
                    if let Some(value) = self.variables.get(name) {
                        break value;
                    }
                    match name.rfind('_') {
                        Some(i) if i > 0 => name = &name[..i],
                        _ => return Err(format!("unknown variable ${word}")),
                    }
                };
                out.push_str(value);
                rest = &tail[1 + name.len()..];
            }
        }
        out.push_str(rest);
        Ok(out)
    }
}

/// Short decimal form: `2`, `0.25`, `-1.5`.
pub fn number(value: f32) -> String {
    let rounded = (f64::from(value) * 1000.0).round() / 1000.0;
    if rounded == 0.0 {
        return "0".into();
    }
    format!("{rounded}")
}

struct Parser<'a> {
    chars: Vec<char>,
    at: usize,
    scope: &'a mut Scope,
    depth: u32,
}

impl Parser<'_> {
    fn skip_space(&mut self) {
        while self.chars.get(self.at).is_some_and(|c| c.is_whitespace()) {
            self.at += 1;
        }
    }

    fn eat(&mut self, wanted: char) -> bool {
        self.skip_space();
        let found = self.chars.get(self.at) == Some(&wanted);
        self.at += usize::from(found);
        found
    }

    fn sum(&mut self) -> Result<f32, String> {
        let mut value = self.product()?;
        loop {
            if self.eat('+') {
                value += self.product()?;
            } else if self.eat('-') {
                value -= self.product()?;
            } else {
                return Ok(value);
            }
        }
    }

    fn product(&mut self) -> Result<f32, String> {
        let mut value = self.atom()?;
        loop {
            if self.eat('*') {
                value *= self.atom()?;
            } else if self.eat('/') {
                value /= self.atom()?;
            } else if self.eat('%') {
                value %= self.atom()?;
            } else {
                return Ok(value);
            }
        }
    }

    fn atom(&mut self) -> Result<f32, String> {
        self.depth += 1;
        if self.depth > 64 {
            return Err("expression is nested too deeply".into());
        }
        let value = self.primary();
        self.depth -= 1;
        value
    }

    fn word(&mut self) -> String {
        let start = self.at;
        while self
            .chars
            .get(self.at)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
        {
            self.at += 1;
        }
        self.chars[start..self.at].iter().collect()
    }

    fn primary(&mut self) -> Result<f32, String> {
        if self.eat('-') {
            return Ok(-self.atom()?);
        }
        if self.eat('(') {
            let value = self.sum()?;
            return self
                .eat(')')
                .then_some(value)
                .ok_or_else(|| "missing ')'".into());
        }
        self.eat('$');
        self.skip_space();
        let first = *self.chars.get(self.at).ok_or("expression ends early")?;
        if first.is_ascii_digit() || first == '.' {
            let start = self.at;
            while self
                .chars
                .get(self.at)
                .is_some_and(|c| c.is_ascii_digit() || *c == '.')
            {
                self.at += 1;
            }
            let text: String = self.chars[start..self.at].iter().collect();
            return text.parse().map_err(|_| format!("bad number '{text}'"));
        }
        let name = self.word();
        if name.is_empty() {
            return Err(format!("unexpected '{first}'"));
        }
        if self.eat('(') {
            let mut args = vec![self.sum()?];
            while self.eat(',') {
                args.push(self.sum()?);
            }
            if !self.eat(')') {
                return Err("missing ')'".into());
            }
            return self.call(&name, &args);
        }
        if let Some(value) = self.scope.variables.get(&name) {
            return value
                .parse()
                .map_err(|_| format!("variable {name} is not a number: '{value}'"));
        }
        match name.as_str() {
            "pi" => Ok(std::f32::consts::PI),
            _ => Err(format!("unknown variable '{name}'")),
        }
    }

    /// Trigonometry works in degrees, like rotations everywhere else.
    fn call(&mut self, name: &str, args: &[f32]) -> Result<f32, String> {
        Ok(match (name, args) {
            ("sin", [a]) => a.to_radians().sin(),
            ("cos", [a]) => a.to_radians().cos(),
            ("tan", [a]) => a.to_radians().tan(),
            ("sqrt", [a]) => a.sqrt(),
            ("abs", [a]) => a.abs(),
            ("floor", [a]) => a.floor(),
            ("round", [a]) => a.round(),
            ("min", [a, b]) => a.min(*b),
            ("max", [a, b]) => a.max(*b),
            ("rand", [a, b]) => a + (b - a) * self.scope.random(),
            _ => {
                return Err(format!(
                    "unknown function {name} with {} values",
                    args.len()
                ));
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        tokenize(line)
            .unwrap()
            .into_iter()
            .map(|t| t.text)
            .collect()
    }

    #[test]
    fn splits_quotes_expressions_and_comments() {
        assert_eq!(
            words("box a desc=\"two words\" at={1 + 2},0,0 color=#fff # note"),
            ["box", "a", "desc=two words", "at={1 + 2},0,0", "color=#fff"]
        );
        assert_eq!(words("  # only a comment"), Vec::<String>::new());
        assert!(tokenize("a \"b").is_err());
        assert!(tokenize("a {1").is_err());
    }

    #[test]
    fn arithmetic_variables_and_functions() {
        let mut scope = Scope::default();
        scope.variables.insert("i".into(), "3".into());
        assert_eq!(scope.eval("2+3*(i-1)").unwrap(), 8.0);
        assert!((scope.eval("cos(i*30)").unwrap()).abs() < 1e-6);
        assert_eq!(scope.expand("leg_$i:{i*2},-{i}").unwrap(), "leg_3:6,-3");
        let r = scope.eval("rand(2,4)").unwrap();
        assert!((2.0..4.0).contains(&r));
        for bad in ["1/0", "foo+1", "2 2", "((((", ""] {
            assert!(scope.eval(bad).is_err(), "{bad}");
        }
        assert!(scope.eval(&"(".repeat(1000)).is_err());
    }
}
