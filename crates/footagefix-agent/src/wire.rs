//! The only way to build an answer for the agent (`docs/design/agent-privacy.md` §4).
//!
//! [`Val`] has no leaf for text made at run time, so a name, an error message or a line of
//! ffmpeg output cannot be put into an answer. [`Kind`] declares what an answer looks like.
//! [`Kind::check`] tests the finished JSON against it again just before it is sent.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::precision::{Grid, Level};

/// What an id names. The letter before the `_` says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdKind {
    File,
    Attempt,
    Job,
    Group,
}

impl IdKind {
    fn letter(self) -> char {
        match self {
            IdKind::File => 'f',
            IdKind::Attempt => 'a',
            IdKind::Job => 'j',
            IdKind::Group => 'g',
        }
    }
}

/// Letters and digits that are hard to confuse; no vowels, so an id cannot spell a word.
const ID_CHARS: &[u8; 28] = b"bcdfghjkmnpqrstvwxz234567890";
const ID_LEN: usize = 10;

/// A random name for a file, an attempt, a job or a group. Not derived from anything.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Id(String);

impl Id {
    /// A fresh id from the system's random source.
    pub fn random(kind: IdKind) -> Id {
        let mut s = String::from(kind.letter());
        s.push('_');
        while s.len() < 2 + ID_LEN {
            let mut b = [0u8; 16];
            getrandom::fill(&mut b).expect("the system has a random source");
            for x in b {
                // Reject the tail so that every character is equally likely.
                if x < 252 && s.len() < 2 + ID_LEN {
                    s.push(ID_CHARS[x as usize % ID_CHARS.len()] as char);
                }
            }
        }
        Id(s)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is(&self, kind: IdKind) -> bool {
        self.0.starts_with(kind.letter())
    }

    /// Reads an id the agent sent. It is only a lookup key until a session knows it.
    pub fn parse(s: &str) -> Option<Id> {
        let (kind, rest) = s.split_once('_')?;
        (matches!(kind, "f" | "a" | "j" | "g")
            && rest.len() == ID_LEN
            && rest.bytes().all(|b| ID_CHARS.contains(&b)))
        .then(|| Id(s.to_string()))
    }
}

impl TryFrom<String> for Id {
    type Error = &'static str;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Id::parse(&s).ok_or("not an id")
    }
}

impl From<Id> for String {
    fn from(i: Id) -> String {
        i.0
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which ids an answer may contain: the ones the session made.
pub trait KnownIds {
    fn knows(&self, kind: IdKind, id: &str) -> bool;
}

impl<F: Fn(IdKind, &str) -> bool> KnownIds for F {
    fn knows(&self, kind: IdKind, id: &str) -> bool {
        self(kind, id)
    }
}

/// A number that went through a [`Grid`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Num(i64);

/// A value on its way to the agent.
#[derive(Clone, Debug)]
pub enum Val {
    Bool(bool),
    /// A word from the program's own text.
    Word(&'static str),
    Num(Num),
    Id(Id),
    List(Vec<Val>),
    Obj(Vec<(&'static str, Val)>),
    /// An answer that was checked before, for example a stored diagnosis.
    Checked(Checked),
}

impl Val {
    /// Rounds down: for "how much is good". 100 % then means all of it.
    pub fn down(grid: Grid, level: Level, raw: f64) -> Val {
        Val::Num(Num(grid.down(level, raw)))
    }
    pub fn near(grid: Grid, level: Level, raw: f64) -> Val {
        Val::Num(Num(grid.near(level, raw)))
    }
    /// Rounds up: for "how much is bad". 0 then means none.
    pub fn up(grid: Grid, level: Level, raw: f64) -> Val {
        Val::Num(Num(grid.up(level, raw)))
    }
    /// A number that says nothing about a file's content ([`Grid::Exact`]).
    pub fn exact(n: usize) -> Val {
        Val::Num(Num(n.min(MAX_EXACT as usize) as i64))
    }

    fn into_json(self) -> Value {
        match self {
            Val::Bool(b) => b.into(),
            Val::Word(w) => w.into(),
            Val::Num(n) => n.0.into(),
            Val::Id(i) => i.0.into(),
            Val::List(v) => v.into_iter().map(Val::into_json).collect(),
            Val::Obj(f) => Value::Object(
                f.into_iter()
                    .map(|(k, v)| (k.to_string(), v.into_json()))
                    .collect::<Map<_, _>>(),
            ),
            Val::Checked(c) => c.0,
        }
    }
}

/// The largest exact number.
pub const MAX_EXACT: i64 = 1_000_000;

/// JSON that passed [`Kind::check`]. It can be stored and sent.
///
/// Reading one back from disk does not check it again; the whole answer is checked when it is
/// sent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Checked(Value);

impl Checked {
    pub fn json(&self) -> &Value {
        &self.0
    }
    pub fn into_json(self) -> Value {
        self.0
    }
    /// A whole number in the top object, for the broker's own decisions.
    pub fn num(&self, key: &str) -> Option<i64> {
        self.0.get(key)?.as_i64()
    }
    pub fn word(&self, key: &str) -> Option<&str> {
        self.0.get(key)?.as_str()
    }
}

/// An answer that did not match its schema. `at` is the schema's own field name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Blocked {
    pub at: &'static str,
}

/// The longest a list may be.
#[derive(Clone, Copy, Debug)]
pub enum Max {
    N(usize),
    /// One entry per band ([`Level::bands`]).
    Bands,
}

impl Max {
    fn at(self, level: Level) -> usize {
        match self {
            Max::N(n) => n,
            Max::Bands => level.bands(),
        }
    }
}

/// What a value may be.
#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Bool,
    /// One of these words.
    Word(&'static [&'static str]),
    /// The name of a repair method ([`crate::vocab::methods`]).
    Method,
    Num(Grid),
    Id(IdKind),
    List(&'static Kind, Max),
    Object(&'static [Field]),
}

/// One field of an object.
#[derive(Clone, Copy, Debug)]
pub struct Field {
    pub name: &'static str,
    pub kind: Kind,
    pub required: bool,
    /// What it means, for the agent.
    pub about: &'static str,
}

/// A field that is always there.
pub const fn field(name: &'static str, kind: Kind, about: &'static str) -> Field {
    Field {
        name,
        kind,
        required: true,
        about,
    }
}

/// A field that may be missing.
pub const fn optional(name: &'static str, kind: Kind, about: &'static str) -> Field {
    Field {
        name,
        kind,
        required: false,
        about,
    }
}

impl Kind {
    /// Turns a value into JSON and checks it.
    pub fn seal(&self, v: Val, level: Level, ids: &dyn KnownIds) -> Result<Checked, Blocked> {
        self.reseal(v.into_json(), level, ids)
    }

    /// Checks JSON that was stored on disk.
    pub fn reseal(&self, v: Value, level: Level, ids: &dyn KnownIds) -> Result<Checked, Blocked> {
        self.check(&v, level, ids)?;
        Ok(Checked(v))
    }

    /// Tests every key, word, number and id of `v`.
    pub fn check(&self, v: &Value, level: Level, ids: &dyn KnownIds) -> Result<(), Blocked> {
        self.check_at("answer", v, level, ids)
    }

    fn check_at(
        &self,
        at: &'static str,
        v: &Value,
        level: Level,
        ids: &dyn KnownIds,
    ) -> Result<(), Blocked> {
        let ok = match (self, v) {
            (Kind::Bool, Value::Bool(_)) => true,
            (Kind::Word(words), Value::String(s)) => words.contains(&s.as_str()),
            (Kind::Method, Value::String(s)) => crate::vocab::methods().contains(&s.as_str()),
            (Kind::Num(g), Value::Number(n)) => n.as_i64().is_some_and(|n| g.contains(level, n)),
            (Kind::Id(k), Value::String(s)) => ids.knows(*k, s),
            (Kind::List(k, max), Value::Array(a)) => {
                for x in a {
                    k.check_at(at, x, level, ids)?;
                }
                a.len() <= max.at(level)
            }
            (Kind::Object(fields), Value::Object(o)) => {
                for f in *fields {
                    match o.get(f.name) {
                        Some(x) => f.kind.check_at(f.name, x, level, ids)?,
                        None if f.required => return Err(Blocked { at: f.name }),
                        None => {}
                    }
                }
                o.keys().all(|k| fields.iter().any(|f| f.name == k))
            }
            _ => false,
        };
        if ok { Ok(()) } else { Err(Blocked { at }) }
    }

    /// The most information one such value can carry, in bits.
    pub fn bits(&self, level: Level) -> f64 {
        let log = |n: f64| n.max(1.0).log2();
        match self {
            Kind::Bool => 1.0,
            Kind::Word(w) => log(w.len() as f64),
            Kind::Method => log(crate::vocab::methods().len() as f64),
            Kind::Num(Grid::Exact(_)) => 0.0,
            Kind::Num(g) => log(g.len(level) as f64),
            // Random, but which one is named can say something: count one in 65 536.
            Kind::Id(_) => 16.0,
            Kind::List(k, max) => {
                let n = max.at(level) as f64;
                n * k.bits(level) + log(n + 1.0)
            }
            Kind::Object(fields) => fields
                .iter()
                .map(|f| f.kind.bits(level) + if f.required { 0.0 } else { 1.0 })
                .sum(),
        }
    }

    /// The JSON Schema of this kind, published to the client.
    pub fn json_schema(&self, level: Level) -> Value {
        match self {
            Kind::Bool => json!({ "type": "boolean" }),
            Kind::Word(w) => json!({ "type": "string", "enum": w }),
            Kind::Method => json!({ "type": "string", "enum": crate::vocab::methods() }),
            Kind::Num(Grid::SyncMs) => {
                json!({ "type": "integer", "minimum": -2000, "maximum": 2000 })
            }
            Kind::Num(_) => json!({ "type": "integer", "minimum": 0 }),
            Kind::Id(k) => json!({
                "type": "string", "pattern": format!("^{}_[a-z0-9]{{{ID_LEN}}}$", k.letter())
            }),
            Kind::List(k, max) => json!({
                "type": "array", "maxItems": max.at(level), "items": k.json_schema(level)
            }),
            Kind::Object(fields) => {
                let mut props = Map::new();
                for f in *fields {
                    let mut s = f.kind.json_schema(level);
                    if let (Value::Object(o), false) = (&mut s, f.about.is_empty()) {
                        o.insert("description".into(), f.about.into());
                    }
                    props.insert(f.name.into(), s);
                }
                let required: Vec<&str> = fields
                    .iter()
                    .filter(|f| f.required)
                    .map(|f| f.name)
                    .collect();
                json!({
                    "type": "object", "properties": props, "required": required,
                    "additionalProperties": false
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: Kind = Kind::Object(&[
        field("state", Kind::Word(&["good", "bad"]), ""),
        optional("size", Kind::Num(Grid::Digits), ""),
        optional("of", Kind::Id(IdKind::File), ""),
        optional("bands", Kind::List(&Kind::Bool, Max::Bands), ""),
    ]);

    fn check(v: Value) -> Result<(), &'static str> {
        let ids = |k: IdKind, s: &str| k == IdKind::File && s == "f_known";
        K.check(&v, Level::Standard, &ids).map_err(|b| b.at)
    }

    #[test]
    fn only_declared_values_pass() {
        assert_eq!(
            check(json!({ "state": "good", "size": 4700, "of": "f_known" })),
            Ok(())
        );
        assert_eq!(check(json!({ "state": "Anna" })), Err("state"));
        assert_eq!(check(json!({ "state": "good", "size": 4736 })), Err("size"));
        assert_eq!(check(json!({ "state": "good", "size": 47.5 })), Err("size"));
        assert_eq!(
            check(json!({ "state": "good", "of": "f_other" })),
            Err("of")
        );
        assert_eq!(
            check(json!({ "state": "good", "name": "Anna" })),
            Err("answer")
        );
        assert_eq!(check(json!({ "size": 1 })), Err("state"));
        assert_eq!(check(json!({ "state": null })), Err("state"));
        assert_eq!(
            check(json!({ "state": "good", "bands": vec![true; 21] })),
            Err("bands")
        );
        assert_eq!(check(json!("good")), Err("answer"));
    }

    #[test]
    fn ids_are_random_and_cannot_spell() {
        let a = Id::random(IdKind::File);
        assert_ne!(a, Id::random(IdKind::File));
        assert_eq!(Id::parse(a.as_str()), Some(a.clone()));
        assert!(a.is(IdKind::File) && !a.is(IdKind::Job));
        for bad in [
            "f_weddinganna",
            "f_short",
            "x_bcdfghjkmn",
            "",
            "f_../../etc",
        ] {
            assert_eq!(Id::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn schema_and_bits() {
        let s = K.json_schema(Level::Strict);
        assert_eq!(s["properties"]["state"]["enum"][1], "bad");
        assert_eq!(s["properties"]["bands"]["maxItems"], 10);
        assert_eq!(s["additionalProperties"], false);
        let bits = K.bits(Level::Strict);
        // state 1, size 5 + 1, id 16 + 1, ten bits + length + 1.
        assert!(
            (bits - (1.0 + 6.0 + 17.0 + 10.0 + 11f64.log2() + 1.0)).abs() < 1e-9,
            "{bits}"
        );
    }
}
