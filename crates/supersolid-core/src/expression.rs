//! The parser behind every typed number: arithmetic with units, functions and
//! names, checked for dimensions so an area never lands in a length field.
//!
//! Results are SI: metres, radians or plain numbers. A bare number in a length
//! means the document unit, and in an angle it means degrees:
//!
//! * a single unit at the end covers a whole plain expression, in brackets or
//!   not: `1/8in`, `2+3cm`, `(2+3cm)`;
//! * a plain number over one with a unit is a fraction of that unit wherever it
//!   stands: `1/8in + 2mm`, `1/8in*2`. One over eight inches is `1/(8in)`;
//! * beside a length in a sum, `min` or `max`, a bare number is a length too:
//!   `1m + 2` is 1002 mm in a millimetre document;
//! * `*` and `/` leave numbers plain: `wall*2 + 1` is twice wall plus 1 mm;
//! * a plain result in a length field is a length in the document unit.
//!
//! Stored formulas keep the unit their bare numbers were typed in (see
//! [`Expression`]), so switching the document unit never changes a model.
use crate::units::{AngleUnit, LengthUnit, Units};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ops::Range;

/// Longest typed or stored expression.
pub const MAX_EXPRESSION_BYTES: usize = 256;
/// Longest parameter or dimension name.
pub const MAX_NAME_BYTES: usize = 64;
/// Bracket nesting limit, which also bounds recursion.
const MAX_DEPTH: usize = 32;
/// A sum this small beside its terms is what rounding left of a zero, as in
/// `0.3 - 0.2 - 0.1`. Shown, it would read -2.8e-17 mm, and dividing by it would
/// give an enormous size. Values end up with seven digits, so none is lost.
const SUM_NOISE: f64 = 1.0e-12;

/// What a field holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quantity {
    Length,
    Angle,
    Number,
}

impl Quantity {
    pub fn dimension(self) -> Dimension {
        match self {
            Self::Length => Dimension::LENGTH,
            Self::Angle => Dimension::ANGLE,
            Self::Number => Dimension::NONE,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Length => "Length",
            Self::Angle => "Angle",
            Self::Number => "Number",
        }
    }
}

/// Powers of length and angle in a value: 2 and 0 for an area.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Dimension {
    pub length: i16,
    pub angle: i16,
}

impl Dimension {
    pub const NONE: Self = Self {
        length: 0,
        angle: 0,
    };
    pub const LENGTH: Self = Self {
        length: 1,
        angle: 0,
    };
    pub const ANGLE: Self = Self {
        length: 0,
        angle: 1,
    };

    fn times(self, other: Self, power: i16) -> Option<Self> {
        Some(Self {
            length: self.length.checked_add(other.length.checked_mul(power)?)?,
            angle: self.angle.checked_add(other.angle.checked_mul(power)?)?,
        })
    }

    fn describe(self) -> &'static str {
        match (self.length, self.angle) {
            (0, 0) => "a plain number",
            (1, 0) => "a length",
            (2, 0) => "an area",
            (3, 0) => "a volume",
            (0, 1) => "an angle",
            _ => "a mix of units",
        }
    }
}

/// A number in SI units with its dimension.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Value {
    pub si: f64,
    pub dimension: Dimension,
}

impl Value {
    pub fn new(si: f64, quantity: Quantity) -> Self {
        Self {
            si,
            dimension: quantity.dimension(),
        }
    }

    fn plain(si: f64) -> Self {
        Self {
            si,
            dimension: Dimension::NONE,
        }
    }
}

/// Where names get their values: sketch dimensions, then document parameters.
/// Lookups ignore case, as names are unique ignoring case.
pub trait NameLookup {
    fn lookup(&self, name: &str) -> Option<Value>;
}

/// A context without names, for fields that take none.
pub struct NoNames;

impl NameLookup for NoNames {
    fn lookup(&self, _: &str) -> Option<Value> {
        None
    }
}

/// Values by name.
#[derive(Clone, Debug, Default)]
pub struct NameTable(HashMap<String, Value>);

impl NameTable {
    pub fn insert(&mut self, name: &str, value: Value) {
        self.0.insert(name.to_ascii_lowercase(), value);
    }
}

impl NameLookup for NameTable {
    fn lookup(&self, name: &str) -> Option<Value> {
        lowercase(name, |name| self.0.get(name).copied())
    }
}

impl<'a> FromIterator<(&'a str, Value)> for NameTable {
    fn from_iter<T: IntoIterator<Item = (&'a str, Value)>>(values: T) -> Self {
        let mut table = Self::default();
        for (name, value) in values {
            table.insert(name, value);
        }
        table
    }
}

/// `inner` names first, then `outer` ones.
pub struct Scoped<'a> {
    pub inner: &'a dyn NameLookup,
    pub outer: &'a dyn NameLookup,
}

impl NameLookup for Scoped<'_> {
    fn lookup(&self, name: &str) -> Option<Value> {
        self.inner.lookup(name).or_else(|| self.outer.lookup(name))
    }
}

/// `f` with `name` in lower case, without allocating: this runs for every name
/// of every formula on each edit.
fn lowercase<R>(name: &str, f: impl FnOnce(&str) -> Option<R>) -> Option<R> {
    let mut buffer = [0u8; MAX_NAME_BYTES];
    let buffer = buffer.get_mut(..name.len())?;
    buffer.copy_from_slice(name.as_bytes());
    buffer.make_ascii_lowercase();
    f(std::str::from_utf8(buffer).ok()?)
}

/// How bare numbers mix with ones that carry units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BareNumbers {
    /// A bare number becomes a length or angle wherever one is needed.
    TakeUnit,
    /// Units go on every term or on none: `1m + 2` is refused. This is how
    /// fields worked before documents had a unit.
    AllOrNone,
}

#[derive(Clone, Copy)]
pub struct ParseContext<'a> {
    pub units: Units,
    pub names: &'a dyn NameLookup,
    pub bare: BareNumbers,
}

impl ParseContext<'static> {
    pub fn new(units: Units) -> Self {
        Self::with_names(units, &NoNames)
    }

    /// Metres, with units on every term or on none: exactly what fields
    /// accepted before documents had a unit.
    pub fn legacy() -> Self {
        Self {
            bare: BareNumbers::AllOrNone,
            ..Self::new(Units::legacy())
        }
    }
}

impl<'a> ParseContext<'a> {
    pub fn with_names(units: Units, names: &'a dyn NameLookup) -> Self {
        Self {
            units,
            names,
            bare: BareNumbers::TakeUnit,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Parsed {
    /// Metres, radians or a plain number. Never overflows an `f32`.
    pub value: f64,
    /// Whether it uses a name, so it is worth storing as a formula.
    pub is_formula: bool,
}

/// Read `text` as a `want`.
pub fn parse(text: &str, want: Quantity, cx: &ParseContext) -> Result<Parsed, ExprError> {
    let tree = Tree::parse(text).map_err(|error| error.explain_marks(want))?;
    let result = evaluate(text, &tree, Some(want), cx)?;
    Ok(Parsed {
        value: result.value.si,
        is_formula: result.uses_names,
    })
}

/// Read `text` as whatever it works out to. A plain result stays plain.
pub fn measure(text: &str, cx: &ParseContext) -> Result<Value, ExprError> {
    let tree = Tree::parse(text).map_err(|error| {
        error.explain_marks(if text.contains('°') {
            Quantity::Angle
        } else {
            Quantity::Length
        })
    })?;
    evaluate(text, &tree, None, cx).map(|result| result.value)
}

/// Read a plain number that may be followed by one of `suffixes`, in any case:
/// `300 W`, `5600K`. For quantities that are not lengths or angles.
pub fn parse_with_suffix(
    text: &str,
    suffixes: &[&str],
    cx: &ParseContext,
) -> Result<f64, ExprError> {
    let trimmed = text.trim();
    for suffix in suffixes {
        let Some(split) = trimmed.len().checked_sub(suffix.len()) else {
            continue;
        };
        if !suffix.is_empty()
            && trimmed.is_char_boundary(split)
            && trimmed[split..].eq_ignore_ascii_case(suffix)
            && let Ok(parsed) = parse(trimmed[..split].trim_end(), Quantity::Number, cx)
        {
            return Ok(parsed.value);
        }
    }
    parse(trimmed, Quantity::Number, cx).map(|parsed| parsed.value)
}

/// Characters of a number with units, without the axis keys x, y and z, which
/// stay free to constrain a running transform.
///
/// The decimal comma and the feet and inch marks are let in although [`parse`]
/// refuses them. It says what to write instead, while a field that swallowed the
/// key would turn `2,5` into 25 and `6"` into 6 mm.
pub fn numeric_input_char(c: char) -> bool {
    c.is_ascii_digit()
        || ".,+-−*/() °".contains(c)
        || "eEmMcCiInNfFtTdDgGrRaA".contains(c)
        || is_mark(c)
}

/// Characters a formula field accepts, with the same exceptions as
/// [`numeric_input_char`].
pub fn formula_input_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || " _.,+-−*/^()=°".contains(c) || is_mark(c)
}

/// Marks for feet and inches, or for minutes and seconds of an angle, straight
/// or as a keyboard curls them.
fn is_mark(c: char) -> bool {
    "'\"′″‘’“”".contains(c)
}

/// What was typed into a field that accepts formulas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    /// `wall` in `wall = 3`, which creates that parameter.
    pub name: Option<&'a str>,
    pub expression: &'a str,
}

/// Split `wall = 3` into its name and expression. A lone `=` in front, which
/// starts a formula where letters are shortcuts, is dropped.
pub fn split_entry(text: &str) -> Entry<'_> {
    match text.split_once('=') {
        Some((name, expression)) => Entry {
            name: Some(name.trim()).filter(|name| !name.is_empty()),
            expression: expression.trim(),
        },
        None => Entry {
            name: None,
            expression: text.trim(),
        },
    }
}

/// Whether `name` can name a parameter or dimension. The error says why not.
pub fn check_name(name: &str) -> Result<(), String> {
    let mut bytes = name.bytes();
    if !bytes
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        || !bytes.all(is_name_byte)
    {
        return Err("Start a name with a letter, then use letters, digits and _.".into());
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(format!("Keep names to {MAX_NAME_BYTES} characters."));
    }
    if unit_named(name).is_some() {
        return Err(format!("{name} is a unit. Choose another name."));
    }
    if name.eq_ignore_ascii_case("e") {
        return Err(format!(
            "{name} is kept for numbers like 1e3. Choose another name."
        ));
    }
    if Function::named(name).is_some() || is_constant(name) {
        return Err(format!(
            "{name} already means something in formulas. Choose another name."
        ));
    }
    Ok(())
}

fn is_constant(name: &str) -> bool {
    name.eq_ignore_ascii_case("pi")
}

fn is_name_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// A formula as stored: its text, and the unit its bare numbers were typed in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expression {
    pub text: String,
    pub unit: LengthUnit,
}

impl Expression {
    pub fn new(text: &str, units: Units) -> Self {
        Self {
            text: text.trim().to_owned(),
            unit: units.length,
        }
    }

    fn context<'a>(&self, names: &'a dyn NameLookup) -> ParseContext<'a> {
        ParseContext::with_names(Units::new(self.unit), names)
    }

    pub fn evaluate(&self, want: Quantity, names: &dyn NameLookup) -> Result<f64, ExprError> {
        parse(&self.text, want, &self.context(names)).map(|parsed| parsed.value)
    }

    /// The names it uses, each once, in the order they appear.
    pub fn names(&self) -> Vec<&str> {
        names(&self.text)
    }

    pub fn uses(&self, name: &str) -> bool {
        name_spans(&self.text).any(|span| self.text[span].eq_ignore_ascii_case(name))
    }

    /// Follow a rename. Returns whether anything changed. A formula that would
    /// get too long for a file is left alone and reported, so the rename can be
    /// refused as a whole.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<bool, ExprError> {
        let Some(text) = self.substitute(from, |_, _| to.to_owned()) else {
            return Ok(false);
        };
        if text.len() > MAX_EXPRESSION_BYTES {
            return error(ExprErrorKind::TooLong, 0..self.text.len());
        }
        self.text = text;
        Ok(true)
    }

    /// Write out the value of `name`, for when it is deleted. Returns whether
    /// anything changed. The formula works out to the same value as before, and
    /// one that is broken stays broken for the same reason.
    ///
    /// `kept` is the number in use now. It replaces the formula where writing
    /// the value out would make it too long for a file.
    pub fn replace_name(
        &mut self,
        name: &str,
        want: Quantity,
        kept: f64,
        names: &dyn NameLookup,
    ) -> bool {
        let Some(value) = names.lookup(name) else {
            return false;
        };
        let before = self.evaluate(want, names);
        let literal = literal(value, self.unit);
        // Inside a larger formula a unit at the very end would cover all of it,
        // and a sign would bind to the wrong operator.
        let safe = value.dimension == Dimension::NONE && value.si >= 0.0;
        let Some(text) = self.substitute(name, |text, span| {
            if safe || text.trim().len() == span.len() {
                literal.clone()
            } else {
                format!("({literal})")
            }
        }) else {
            return false;
        };
        self.text = text;
        let same = self.text.len() <= MAX_EXPRESSION_BYTES
            && before.as_ref().is_ok_and(|before| {
                self.evaluate(want, names)
                    .is_ok_and(|after| (after - before).abs() <= before.abs() * 1.0e-12)
            });
        match before {
            Ok(before) if !same => {
                self.text = self::literal(Value::new(before, want), self.unit);
            }
            Err(_) if self.text.len() > MAX_EXPRESSION_BYTES => {
                self.text = self::literal(Value::new(kept, want), self.unit);
            }
            _ => {}
        }
        true
    }

    /// The text with every `name` replaced, or `None` when it has none.
    fn substitute(
        &self,
        name: &str,
        with: impl Fn(&str, &Range<usize>) -> String,
    ) -> Option<String> {
        let mut out = String::with_capacity(self.text.len());
        let mut copied = 0;
        for span in name_spans(&self.text) {
            if self.text[span.clone()].eq_ignore_ascii_case(name) {
                out.push_str(&self.text[copied..span.start]);
                out.push_str(&with(&self.text, &span));
                copied = span.end;
            }
        }
        if copied == 0 {
            return None;
        }
        out.push_str(&self.text[copied..]);
        Some(out)
    }
}

/// `value` written so it reads back the same, with its unit.
pub(crate) fn literal(value: Value, unit: LengthUnit) -> String {
    use crate::units::full_text;
    match value.dimension {
        Dimension::LENGTH => format!("{}{}", full_text(value.si, unit.metres()), unit.symbol()),
        Dimension::ANGLE => format!("{}deg", full_text(value.si, AngleUnit::Degree.radians())),
        _ => full_text(value.si, 1.0),
    }
}

/// The names `text` uses, each once, in the order they appear. Works on text
/// that does not parse yet.
pub fn names(text: &str) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for span in name_spans(text) {
        let name = &text[span];
        if !names.iter().any(|known| known.eq_ignore_ascii_case(name)) {
            names.push(name);
        }
    }
    names
}

fn name_spans(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut lexer = Lexer { text, at: 0 };
    std::iter::from_fn(move || {
        loop {
            let token = match lexer.next() {
                Ok(token) => token,
                // Skip what cannot be read and look on.
                Err(error) => {
                    lexer.at = error.at.end.max(lexer.at);
                    continue;
                }
            };
            match token.kind {
                TokenKind::End => return None,
                TokenKind::Word => {
                    let word = &text[token.span.clone()];
                    if unit_named(word).is_none()
                        && Function::named(word).is_none()
                        && !is_constant(word)
                        && !word.eq_ignore_ascii_case("e")
                    {
                        return Some(token.span);
                    }
                }
                _ => {}
            }
        }
    })
}

/// One named value of a set that may refer to each other, such as the document
/// parameters or the dimensions of a sketch.
#[derive(Clone, Copy, Debug)]
pub struct Named<'a> {
    pub name: &'a str,
    /// `None` for a plain number, which `value` holds.
    pub expression: Option<&'a Expression>,
    pub quantity: Quantity,
    /// The last good value. It stands in while the expression cannot be read.
    pub value: f64,
}

/// Evaluate a set in dependency order. `outer` supplies names outside the set.
/// Each result is the new value, or the reason the item keeps its last one;
/// everything that uses such an item is evaluated with that last value.
pub fn evaluate_all(items: &[Named<'_>], outer: &dyn NameLookup) -> Vec<Result<f64, ExprError>> {
    evaluate_accepted(items, outer, |_, _| true)
}

/// [`evaluate_all`] for items that cannot have every value. `accepts` gets an
/// item's index and new value. One it turns down is still returned, but the
/// items that use it are evaluated with its last value, as for an error.
pub fn evaluate_accepted(
    items: &[Named<'_>],
    outer: &dyn NameLookup,
    accepts: impl Fn(usize, f64) -> bool,
) -> Vec<Result<f64, ExprError>> {
    let mut index: HashMap<String, usize> = HashMap::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        index.entry(item.name.to_ascii_lowercase()).or_insert(i);
    }
    let mut last_user = vec![usize::MAX; items.len()];
    let uses: Vec<Vec<usize>> = items
        .iter()
        .enumerate()
        .map(|(user, item)| {
            let mut uses = Vec::new();
            if let Some(expression) = item.expression {
                for span in name_spans(&expression.text) {
                    if let Some(i) =
                        lowercase(&expression.text[span], |name| index.get(name).copied())
                        && std::mem::replace(&mut last_user[i], user) != user
                    {
                        uses.push(i);
                    }
                }
            }
            uses
        })
        .collect();

    struct Set<'a> {
        index: &'a HashMap<String, usize>,
        values: &'a [Value],
        outer: &'a dyn NameLookup,
    }
    impl NameLookup for Set<'_> {
        fn lookup(&self, name: &str) -> Option<Value> {
            lowercase(name, |name| self.index.get(name).map(|&i| self.values[i]))
                .or_else(|| self.outer.lookup(name))
        }
    }

    let mut values: Vec<Value> = items
        .iter()
        .map(|item| Value::new(item.value, item.quantity))
        .collect();
    let mut results: Vec<Result<f64, ExprError>> =
        items.iter().map(|item| Ok(item.value)).collect();
    let groups = dependency_groups(&uses);
    let mut loops = LoopSearch::new(&uses, &groups);
    for group in &groups {
        if let [i] = group[..]
            && !uses[i].contains(&i)
        {
            let Some(expression) = items[i].expression else {
                continue;
            };
            results[i] = expression.evaluate(
                items[i].quantity,
                &Set {
                    index: &index,
                    values: &values,
                    outer,
                },
            );
            if let Ok(value) = results[i]
                && accepts(i, value)
            {
                values[i].si = value;
            }
            continue;
        }
        let mut found = Vec::new();
        for &i in group {
            // Set already when an earlier member's loop runs through this one.
            if results[i].is_err() {
                continue;
            }
            if found.is_empty() || loops.steps_left > 0 {
                found = loops.shortest(i);
            }
            let mut report = |member: usize, start: usize| {
                if results[member].is_ok() {
                    let path = found[start..].iter().chain(&found[..start]);
                    let end = items[member].expression.map_or(0, |e| e.text.len());
                    results[member] = Err(ExprError {
                        kind: ExprErrorKind::cycle(path.map(|&i| items[i].name)),
                        at: 0..end,
                    });
                }
            };
            for (start, &member) in found.iter().enumerate() {
                report(member, start);
            }
            report(i, 0);
        }
    }
    results
}

/// Strongly connected groups of `uses`, dependencies first (Tarjan, without
/// recursion so a long chain cannot exhaust the browser's small stack). A group
/// of more than one item is a loop.
fn dependency_groups(uses: &[Vec<usize>]) -> Vec<Vec<usize>> {
    const NEW: usize = usize::MAX;
    let count = uses.len();
    let mut order = vec![NEW; count];
    let mut low = vec![0; count];
    let mut waiting = vec![false; count];
    let mut stack = Vec::new();
    let mut groups = Vec::new();
    let mut next = 0;
    for root in 0..count {
        if order[root] != NEW {
            continue;
        }
        let mut path = vec![(root, 0)];
        while let Some(&mut (item, ref mut visited)) = path.last_mut() {
            if *visited == 0 {
                order[item] = next;
                low[item] = next;
                next += 1;
                stack.push(item);
                waiting[item] = true;
            }
            if let Some(&used) = uses[item].get(*visited) {
                *visited += 1;
                if order[used] == NEW {
                    path.push((used, 0));
                } else if waiting[used] {
                    low[item] = low[item].min(order[used]);
                }
                continue;
            }
            path.pop();
            if let Some(&(parent, _)) = path.last() {
                low[parent] = low[parent].min(low[item]);
            }
            if low[item] == order[item] {
                let start = stack.iter().rposition(|&i| i == item).unwrap_or(0);
                let group = stack.split_off(start);
                for &i in &group {
                    waiting[i] = false;
                }
                groups.push(group);
            }
        }
    }
    groups
}

/// Finds loops to report among items that all lead to each other.
struct LoopSearch<'a> {
    uses: &'a [Vec<usize>],
    /// The group each item is in.
    group: Vec<usize>,
    /// The search that last reached each item, and the item it came from.
    reached: Vec<(usize, usize)>,
    searches: usize,
    /// Every member of a group gets a loop it is part of while this lasts. In a
    /// tangle of hundreds the rest are shown the last loop found, which they
    /// lead to as well, so an edit still takes less than a frame.
    steps_left: usize,
}

impl<'a> LoopSearch<'a> {
    const STEPS: usize = 250_000;

    fn new(uses: &'a [Vec<usize>], groups: &[Vec<usize>]) -> Self {
        let mut group = vec![0; uses.len()];
        for (number, members) in groups.iter().enumerate() {
            for &i in members {
                group[i] = number;
            }
        }
        Self {
            uses,
            group,
            reached: vec![(0, 0); uses.len()],
            searches: 0,
            steps_left: Self::STEPS,
        }
    }

    /// The shortest way from `start` back to itself inside its group.
    fn shortest(&mut self, start: usize) -> Vec<usize> {
        self.searches += 1;
        let mut queue = std::collections::VecDeque::from([start]);
        while let Some(item) = queue.pop_front() {
            self.steps_left = self.steps_left.saturating_sub(self.uses[item].len());
            for &used in &self.uses[item] {
                if used == start {
                    let mut path = vec![item];
                    let mut last = item;
                    while last != start {
                        last = self.reached[last].1;
                        path.push(last);
                    }
                    path.reverse();
                    return path;
                }
                if self.group[used] == self.group[start] && self.reached[used].0 != self.searches {
                    self.reached[used] = (self.searches, item);
                    queue.push_back(used);
                }
            }
        }
        vec![start]
    }
}

/// Why text could not be read, and where in it the trouble is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExprError {
    pub kind: ExprErrorKind,
    /// Bytes of the text to point at.
    pub at: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExprErrorKind {
    Empty,
    TooLong,
    TooDeep,
    Unexpected(char),
    /// `5'6"` where a length goes.
    FeetAndInches,
    /// `15'` where an angle goes.
    MinutesAndSeconds,
    BadNumber(String),
    DecimalComma,
    MissingValue,
    MissingOperator,
    NumberBeforeUnit(String),
    OpenBracket,
    ExtraBracket,
    UnknownUnit(String),
    UnitTwice(String),
    UnknownName(String),
    /// `e` used as a name.
    ExponentName(String),
    UnknownFunction(String),
    FunctionBrackets(&'static str),
    ArgumentCount(&'static str),
    PlainStep(&'static str),
    StepNotPositive,
    NotAnAngle(&'static str),
    DivideByZero,
    NoValue(&'static str),
    BadPower,
    BadRoot,
    MixedSum(Dimension, Dimension),
    WrongQuantity {
        found: Dimension,
        want: Quantity,
    },
    TooLarge,
    TooSmall,
    /// Each name uses the next, and the last uses the first. When there are
    /// `more`, these are the first few of a longer loop.
    Cycle {
        names: Vec<String>,
        more: bool,
    },
}

impl ExprErrorKind {
    /// The loop through `path`, keeping the names its message shows: hundreds of
    /// parameters can share one loop, and each reports it.
    pub(crate) fn cycle<'a>(path: impl IntoIterator<Item = &'a str>) -> Self {
        const SHOWN: usize = 4;
        let mut path = path.into_iter();
        Self::Cycle {
            names: path.by_ref().take(SHOWN).map(str::to_owned).collect(),
            more: path.next().is_some(),
        }
    }
}

impl std::error::Error for ExprError {}

impl std::fmt::Display for ExprError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use ExprErrorKind as Kind;
        match &self.kind {
            Kind::Empty => write!(f, "Type a value, for example 25 or 1/8in."),
            Kind::TooLong => write!(f, "Keep formulas to {MAX_EXPRESSION_BYTES} characters."),
            Kind::TooDeep => write!(f, "Use fewer brackets inside brackets."),
            Kind::Unexpected(c) => write!(f, "Remove {c}. It has no meaning here."),
            Kind::FeetAndInches => write!(f, "Write feet and inches as 5ft + 6in."),
            Kind::MinutesAndSeconds => {
                write!(f, "Write parts of a degree as decimals, for example 30.5.")
            }
            Kind::BadNumber(text) => {
                write!(f, "{text} is not a number. Use one point, for example 2.5.")
            }
            Kind::DecimalComma => write!(f, "Use a point for decimals, for example 2.5."),
            Kind::MissingValue => write!(f, "A number is missing here. Add one."),
            Kind::MissingOperator => {
                write!(f, "Put +, -, * or / between these two values.")
            }
            Kind::NumberBeforeUnit(unit) => {
                write!(f, "Put a number before {unit}, for example 1{unit}.")
            }
            Kind::OpenBracket => write!(f, "Close the bracket with )."),
            Kind::ExtraBracket => write!(f, "Remove this ), or add a ( before it."),
            Kind::UnknownUnit(unit) => write!(
                f,
                "{unit} is not a unit. Use mm, cm, m, in, ft, deg or rad, \
                 or put * before it to multiply."
            ),
            Kind::UnitTwice(unit) => {
                write!(f, "This already has a unit. Remove {unit}.")
            }
            Kind::UnknownName(name) => write!(
                f,
                "Nothing is called {name}. Check the spelling, or add it as a parameter."
            ),
            Kind::ExponentName(name) => write!(
                f,
                "{name} is kept for numbers like 1e3. Use another name, or type 2.71828 for \
                 the constant."
            ),
            Kind::UnknownFunction(name) => write!(
                f,
                "There is no function called {name}. Use {}, or put * before the bracket.",
                Function::LIST
            ),
            Kind::FunctionBrackets(name) => {
                write!(f, "Put brackets after {name}, for example {name}(4).")
            }
            Kind::ArgumentCount(name) => match *name {
                "min" | "max" => write!(
                    f,
                    "Give {name} two or more values, for example {name}(2, 3)."
                ),
                "round" | "floor" | "ceil" => write!(
                    f,
                    "Give {name} a value and, if you like, a step: {name}(7.3, 0.5)."
                ),
                _ => write!(f, "Give {name} one value, for example {name}(4)."),
            },
            Kind::PlainStep(name) => write!(
                f,
                "Give {name} a step in the same unit, for example {name}(7.3mm, 0.5mm)."
            ),
            Kind::StepNotPositive => write!(f, "Make the step larger than zero."),
            Kind::NotAnAngle(name) => {
                write!(f, "Give {name} an angle, for example {name}(30deg).")
            }
            Kind::DivideByZero => write!(f, "This divides by zero. Change the value after /."),
            Kind::NoValue(name) => {
                write!(f, "{name} has no value here. Change what is inside it.")
            }
            Kind::BadPower => write!(
                f,
                "Use a plain number after ^. Lengths and angles need a whole number."
            ),
            Kind::BadRoot => write!(f, "Give sqrt a plain number or an area."),
            Kind::MixedSum(a, b) if *a == Dimension::NONE || *b == Dimension::NONE => {
                let other = if *a == Dimension::NONE { b } else { a };
                write!(
                    f,
                    "One side is {} and the other a plain number. Give both the same unit.",
                    other.describe()
                )
            }
            Kind::MixedSum(a, b) => write!(
                f,
                "One side is {} and the other {}. Use the same kind on both sides.",
                a.describe(),
                b.describe()
            ),
            Kind::WrongQuantity { found, want } => write!(
                f,
                "That works out to {}. This field needs {}.",
                found.describe(),
                want.dimension().describe()
            ),
            Kind::TooLarge => write!(f, "That number is too large. Use a smaller one."),
            Kind::TooSmall => write!(
                f,
                "That number is too close to zero. Use 0 or a larger one."
            ),
            Kind::Cycle { names, more } => write_cycle(f, names, *more),
        }
    }
}

fn write_cycle(f: &mut std::fmt::Formatter<'_>, names: &[String], more: bool) -> std::fmt::Result {
    let Some(first) = names.first() else {
        return write!(f, "This uses itself. Change it.");
    };
    if names.len() == 1 {
        return write!(
            f,
            "{first} uses itself. Take {first} out of its own formula."
        );
    }
    let links = names.len() - usize::from(more);
    for (i, name) in names.iter().take(links).enumerate() {
        let used = &names[(i + 1) % names.len()];
        let lead = match i {
            0 => "",
            _ if i + 1 == links && !more => ", and ",
            _ => ", ",
        };
        write!(f, "{lead}{name} uses {used}")?;
    }
    if more {
        write!(f, ", and so on back to {first}")?;
    }
    write!(f, ". Change one of them.")
}

impl ExprError {
    /// The message for something that carries on with its last good value,
    /// such as a feature whose formula lost a name. `label` is what the field
    /// is called and `kept` the value with its unit.
    pub fn while_kept(&self, label: &str, kept: &str) -> String {
        match &self.kind {
            ExprErrorKind::UnknownName(name) => {
                format!("{label} uses {name}, which no longer exists. Kept at {kept}.")
            }
            _ => format!("{label} kept at {kept}. {self}"),
        }
    }

    /// Without its mark, `6"` is 6 in the document unit, so say what to write
    /// instead of asking to remove it. In a plain number it has to go.
    fn explain_marks(mut self, want: Quantity) -> Self {
        if let ExprErrorKind::Unexpected(c) = self.kind
            && is_mark(c)
        {
            match want {
                Quantity::Length => self.kind = ExprErrorKind::FeetAndInches,
                Quantity::Angle => self.kind = ExprErrorKind::MinutesAndSeconds,
                Quantity::Number => {}
            }
        }
        self
    }
}

fn error<T>(kind: ExprErrorKind, at: Range<usize>) -> Result<T, ExprError> {
    Err(ExprError { kind, at })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Length(LengthUnit),
    Angle(AngleUnit),
}

impl Unit {
    fn factor(self) -> f64 {
        match self {
            Self::Length(unit) => unit.metres(),
            Self::Angle(unit) => unit.radians(),
        }
    }

    fn dimension(self) -> Dimension {
        match self {
            Self::Length(_) => Dimension::LENGTH,
            Self::Angle(_) => Dimension::ANGLE,
        }
    }
}

fn unit_named(word: &str) -> Option<Unit> {
    if let Some(unit) = LengthUnit::from_symbol(word) {
        return Some(Unit::Length(unit));
    }
    [AngleUnit::Degree, AngleUnit::Radian]
        .into_iter()
        .find(|unit| unit.symbol().eq_ignore_ascii_case(word))
        .map(Unit::Angle)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Function {
    Abs,
    Min,
    Max,
    Round,
    Floor,
    Ceil,
    Sqrt,
    Sin,
    Cos,
    Tan,
}

impl Function {
    const ALL: [Self; 10] = [
        Self::Abs,
        Self::Min,
        Self::Max,
        Self::Round,
        Self::Floor,
        Self::Ceil,
        Self::Sqrt,
        Self::Sin,
        Self::Cos,
        Self::Tan,
    ];
    const LIST: &str = "abs, min, max, round, floor, ceil, sqrt, sin, cos or tan";

    fn name(self) -> &'static str {
        match self {
            Self::Abs => "abs",
            Self::Min => "min",
            Self::Max => "max",
            Self::Round => "round",
            Self::Floor => "floor",
            Self::Ceil => "ceil",
            Self::Sqrt => "sqrt",
            Self::Sin => "sin",
            Self::Cos => "cos",
            Self::Tan => "tan",
        }
    }

    fn named(word: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|function| function.name().eq_ignore_ascii_case(word))
    }

    fn accepts(self, arguments: usize) -> bool {
        match self {
            Self::Min | Self::Max => arguments >= 2,
            Self::Round | Self::Floor | Self::Ceil => (1..=2).contains(&arguments),
            _ => arguments == 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TokenKind {
    Number(f64),
    /// A name, function or unit. Which one depends on where it stands.
    Word,
    /// `°`, which can only be a unit.
    Degree,
    Symbol(u8),
    End,
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokenKind,
    span: Range<usize>,
}

struct Lexer<'a> {
    text: &'a str,
    at: usize,
}

impl Lexer<'_> {
    fn next(&mut self) -> Result<Token, ExprError> {
        let rest = &self.text[self.at..];
        let rest = rest.trim_start();
        let start = self.text.len() - rest.len();
        let Some(c) = rest.chars().next() else {
            self.at = start;
            return Ok(Token {
                kind: TokenKind::End,
                span: start..start,
            });
        };
        let bytes = rest.as_bytes();
        let (kind, length) = match c {
            '0'..='9' | '.' => {
                let mut end = bytes
                    .iter()
                    .position(|c| !c.is_ascii_digit() && *c != b'.')
                    .unwrap_or(bytes.len());
                // An exponent needs digits; otherwise the e starts a word.
                if matches!(bytes.get(end), Some(b'e' | b'E')) {
                    let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
                    let digits = bytes[end + 1 + sign..]
                        .iter()
                        .take_while(|c| c.is_ascii_digit())
                        .count();
                    if digits > 0 {
                        end += 1 + sign + digits;
                    }
                }
                match rest[..end].parse::<f64>() {
                    Ok(value) if value.is_finite() => (TokenKind::Number(value), end),
                    Ok(_) => return error(ExprErrorKind::TooLarge, start..start + end),
                    Err(_) => {
                        return error(
                            ExprErrorKind::BadNumber(rest[..end].to_owned()),
                            start..start + end,
                        );
                    }
                }
            }
            '_' | 'a'..='z' | 'A'..='Z' => (
                TokenKind::Word,
                bytes
                    .iter()
                    .position(|&c| !is_name_byte(c))
                    .unwrap_or(bytes.len()),
            ),
            '+' | '-' | '*' | '/' | '^' | '(' | ')' | ',' => (TokenKind::Symbol(bytes[0]), 1),
            // Text copied from a label is typeset with these.
            '−' => (TokenKind::Symbol(b'-'), c.len_utf8()),
            '°' => (TokenKind::Degree, c.len_utf8()),
            _ => {
                return error(ExprErrorKind::Unexpected(c), start..start + c.len_utf8());
            }
        };
        self.at = start + length;
        Ok(Token {
            kind,
            span: start..self.at,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operator {
    Add,
    Subtract,
    Multiply,
    Divide,
    Power,
}

#[derive(Debug)]
enum Node {
    Number(f64),
    Pi,
    Name,
    Unit(Box<Tree>, Unit, Range<usize>),
    Negate(Box<Tree>),
    Binary(Operator, Box<[Tree; 2]>),
    Call(Function, Vec<Tree>),
    Group(Box<Tree>),
}

#[derive(Debug)]
struct Tree {
    node: Node,
    span: Range<usize>,
}

impl Tree {
    fn parse(text: &str) -> Result<Self, ExprError> {
        if text.len() > MAX_EXPRESSION_BYTES {
            return error(ExprErrorKind::TooLong, MAX_EXPRESSION_BYTES..text.len());
        }
        let mut lexer = Lexer { text, at: 0 };
        let token = lexer.next()?;
        if token.kind == TokenKind::End {
            return error(ExprErrorKind::Empty, 0..text.len());
        }
        let mut parser = Parser {
            lexer,
            token,
            before: 0,
        };
        let tree = parser.sum(0)?;
        let end = parser.token.span.clone();
        match parser.token.kind {
            TokenKind::End => Ok(tree),
            TokenKind::Symbol(b')') => error(ExprErrorKind::ExtraBracket, end),
            TokenKind::Symbol(b',') => error(ExprErrorKind::DecimalComma, end),
            _ => error(ExprErrorKind::MissingOperator, end),
        }
    }

    /// The expression inside any signs and brackets around all of it.
    fn bare(&self) -> &Self {
        match &self.node {
            Node::Group(inner) | Node::Negate(inner) => inner.bare(),
            _ => self,
        }
    }

    /// The unit of a number written with one, such as `8in` or `-8in`.
    fn written_unit(&self) -> Option<Unit> {
        match &self.node {
            Node::Unit(_, unit, _) => Some(*unit),
            Node::Negate(inner) => inner.written_unit(),
            _ => None,
        }
    }

    /// The unit that ends the expression, if it is the only one in it.
    fn sole_trailing_unit(&self) -> Option<Unit> {
        fn count(tree: &Tree, last: &mut Option<(usize, Unit)>) -> usize {
            match &tree.node {
                Node::Number(_) | Node::Pi | Node::Name => 0,
                Node::Unit(inner, unit, span) => {
                    *last = Some((span.end, *unit));
                    1 + count(inner, last)
                }
                Node::Negate(inner) | Node::Group(inner) => count(inner, last),
                Node::Binary(_, sides) => sides.iter().map(|side| count(side, last)).sum(),
                Node::Call(_, arguments) => arguments.iter().map(|a| count(a, last)).sum(),
            }
        }
        let mut last = None;
        if count(self, &mut last) != 1 {
            return None;
        }
        last.filter(|(end, _)| *end == self.span.end)
            .map(|(_, unit)| unit)
    }
}

struct Parser<'a> {
    lexer: Lexer<'a>,
    token: Token,
    /// Where the token before this one ended.
    before: usize,
}

impl Parser<'_> {
    fn advance(&mut self) -> Result<Token, ExprError> {
        self.before = self.token.span.end;
        let next = self.lexer.next()?;
        Ok(std::mem::replace(&mut self.token, next))
    }

    fn take(&mut self, symbol: u8) -> Result<bool, ExprError> {
        let found = self.token.kind == TokenKind::Symbol(symbol);
        if found {
            self.advance()?;
        }
        Ok(found)
    }

    fn sum(&mut self, depth: usize) -> Result<Tree, ExprError> {
        let mut left = self.product(depth)?;
        loop {
            let operator = match self.token.kind {
                TokenKind::Symbol(b'+') => Operator::Add,
                TokenKind::Symbol(b'-') => Operator::Subtract,
                _ => return Ok(left),
            };
            self.advance()?;
            let right = self.product(depth)?;
            left = binary(operator, left, right);
        }
    }

    fn product(&mut self, depth: usize) -> Result<Tree, ExprError> {
        let mut left = self.signed(depth)?;
        loop {
            let operator = match self.token.kind {
                TokenKind::Symbol(b'*') => Operator::Multiply,
                TokenKind::Symbol(b'/') => Operator::Divide,
                _ => return Ok(left),
            };
            self.advance()?;
            let right = self.signed(depth)?;
            left = binary(operator, left, right);
        }
    }

    fn signed(&mut self, depth: usize) -> Result<Tree, ExprError> {
        if depth > MAX_DEPTH {
            return error(ExprErrorKind::TooDeep, self.token.span.clone());
        }
        let start = self.token.span.start;
        let mut negative = false;
        loop {
            if self.take(b'-')? {
                negative = !negative;
            } else if !self.take(b'+')? {
                break;
            }
        }
        let mut tree = self.quantity(depth)?;
        if self.take(b'^')? {
            let exponent = self.signed(depth + 1)?;
            tree = binary(Operator::Power, tree, exponent);
        }
        if negative {
            let span = start..tree.span.end;
            tree = Tree {
                node: Node::Negate(Box::new(tree)),
                span,
            };
        }
        Ok(tree)
    }

    /// A value and the unit after it, if there is one.
    fn quantity(&mut self, depth: usize) -> Result<Tree, ExprError> {
        let value = self.value(depth)?;
        let word = &self.lexer.text[self.token.span.clone()];
        let unit = match self.token.kind {
            TokenKind::Degree => Unit::Angle(AngleUnit::Degree),
            TokenKind::Word => match unit_named(word) {
                Some(unit) => unit,
                None => {
                    return error(
                        ExprErrorKind::UnknownUnit(word.to_owned()),
                        self.token.span.clone(),
                    );
                }
            },
            _ => return Ok(value),
        };
        let token = self.advance()?;
        Ok(Tree {
            span: value.span.start..token.span.end,
            node: Node::Unit(Box::new(value), unit, token.span),
        })
    }

    fn value(&mut self, depth: usize) -> Result<Tree, ExprError> {
        let token = self.token.clone();
        match token.kind {
            TokenKind::Number(value) => {
                self.advance()?;
                Ok(Tree {
                    node: Node::Number(value),
                    span: token.span,
                })
            }
            TokenKind::Symbol(b'(') => {
                self.advance()?;
                let inner = self.sum(depth + 1)?;
                self.close(&token)?;
                Ok(Tree {
                    node: Node::Group(Box::new(inner)),
                    span: token.span.start..self.before,
                })
            }
            TokenKind::Word => self.word(depth, token),
            TokenKind::Symbol(b')') if self.before > 0 => {
                error(ExprErrorKind::MissingValue, token.span)
            }
            TokenKind::Symbol(b')') => error(ExprErrorKind::ExtraBracket, token.span),
            _ => error(ExprErrorKind::MissingValue, token.span),
        }
    }

    fn word(&mut self, depth: usize, token: Token) -> Result<Tree, ExprError> {
        let word = &self.lexer.text[token.span.clone()];
        let function = Function::named(word);
        self.advance()?;
        if self.token.kind != TokenKind::Symbol(b'(') {
            if let Some(function) = function {
                return error(ExprErrorKind::FunctionBrackets(function.name()), token.span);
            }
            if unit_named(word).is_some() {
                return error(ExprErrorKind::NumberBeforeUnit(word.to_owned()), token.span);
            }
            if word.eq_ignore_ascii_case("e") {
                return error(ExprErrorKind::ExponentName(word.to_owned()), token.span);
            }
            return Ok(Tree {
                node: if is_constant(word) {
                    Node::Pi
                } else {
                    Node::Name
                },
                span: token.span,
            });
        }
        let Some(function) = function else {
            return error(ExprErrorKind::UnknownFunction(word.to_owned()), token.span);
        };
        let bracket = self.advance()?;
        let mut arguments = Vec::new();
        if self.token.kind != TokenKind::Symbol(b')') {
            loop {
                arguments.push(self.sum(depth + 1)?);
                if !self.take(b',')? {
                    break;
                }
            }
        }
        self.close(&bracket)?;
        let span = token.span.start..self.before;
        if !function.accepts(arguments.len()) {
            return error(ExprErrorKind::ArgumentCount(function.name()), span);
        }
        Ok(Tree {
            node: Node::Call(function, arguments),
            span,
        })
    }

    fn close(&mut self, open: &Token) -> Result<(), ExprError> {
        match self.token.kind {
            TokenKind::Symbol(b')') => self.advance().map(|_| ()),
            TokenKind::End => error(ExprErrorKind::OpenBracket, open.span.clone()),
            TokenKind::Symbol(b',') => error(ExprErrorKind::DecimalComma, self.token.span.clone()),
            _ => error(ExprErrorKind::MissingOperator, self.token.span.clone()),
        }
    }
}

fn binary(operator: Operator, left: Tree, right: Tree) -> Tree {
    Tree {
        span: left.span.start..right.span.end,
        node: Node::Binary(operator, Box::new([left, right])),
    }
}

struct Evaluation {
    value: Value,
    uses_names: bool,
}

fn evaluate(
    text: &str,
    tree: &Tree,
    want: Option<Quantity>,
    cx: &ParseContext,
) -> Result<Evaluation, ExprError> {
    // `1/8in` is an eighth of an inch: read the expression without its unit,
    // and if it is plain, the unit covers all of it.
    let whole = match cx.bare {
        BareNumbers::TakeUnit => tree.bare(),
        BareNumbers::AllOrNone => tree,
    };
    if let Some(unit) = whole.sole_trailing_unit() {
        let mut evaluator = Evaluator::new(text, cx, want, true);
        if let Ok(value) = evaluator.evaluate(tree)
            && value.dimension == Dimension::NONE
        {
            let value = Value {
                si: value.si * unit.factor(),
                dimension: unit.dimension(),
            };
            return evaluator.finish(tree, value);
        }
    }
    let mut evaluator = Evaluator::new(text, cx, want, false);
    let value = evaluator.evaluate(tree)?;
    evaluator.finish(tree, value)
}

struct Evaluator<'a> {
    text: &'a str,
    cx: &'a ParseContext<'a>,
    want: Option<Quantity>,
    /// Read past the one unit in the expression.
    skip_unit: bool,
    uses_names: bool,
    has_units: bool,
}

impl<'a> Evaluator<'a> {
    fn new(
        text: &'a str,
        cx: &'a ParseContext<'a>,
        want: Option<Quantity>,
        skip_unit: bool,
    ) -> Self {
        Self {
            text,
            cx,
            want,
            skip_unit,
            uses_names: false,
            has_units: false,
        }
    }

    fn finish(self, tree: &Tree, mut value: Value) -> Result<Evaluation, ExprError> {
        if let Some(want) = self.want {
            let bare = value.dimension == Dimension::NONE
                && (self.cx.bare == BareNumbers::TakeUnit || !self.has_units);
            if bare && want != Quantity::Number {
                value = self.with_unit(value, want.dimension());
            }
            if value.dimension != want.dimension() {
                return error(
                    ExprErrorKind::WrongQuantity {
                        found: value.dimension,
                        want,
                    },
                    tree.span.clone(),
                );
            }
        }
        // Values are stored as `f32` in the end; one that would become
        // infinite or vanish there is refused here, where it can be explained.
        if !(value.si as f32).is_finite() {
            return error(ExprErrorKind::TooLarge, tree.span.clone());
        }
        if value.si != 0.0 && value.si as f32 == 0.0 {
            return error(ExprErrorKind::TooSmall, tree.span.clone());
        }
        Ok(Evaluation {
            value,
            uses_names: self.uses_names,
        })
    }

    /// Give a bare value the document's unit of `dimension`.
    fn with_unit(&self, value: Value, dimension: Dimension) -> Value {
        let factor = if dimension == Dimension::ANGLE {
            Units::ANGLE.radians()
        } else {
            self.cx.units.length.metres()
        };
        Value {
            si: value.si * factor,
            dimension,
        }
    }

    fn evaluate(&mut self, tree: &Tree) -> Result<Value, ExprError> {
        let value = match &tree.node {
            Node::Number(value) => Value::plain(*value),
            Node::Pi => Value::plain(std::f64::consts::PI),
            Node::Name => {
                let name = &self.text[tree.span.clone()];
                let Some(value) = self.cx.names.lookup(name) else {
                    return error(
                        ExprErrorKind::UnknownName(name.to_owned()),
                        tree.span.clone(),
                    );
                };
                self.uses_names = true;
                self.has_units |= value.dimension != Dimension::NONE;
                value
            }
            Node::Unit(inner, unit, span) => {
                let value = self.evaluate(inner)?;
                if value.dimension != Dimension::NONE {
                    return error(
                        ExprErrorKind::UnitTwice(self.text[span.clone()].to_owned()),
                        span.clone(),
                    );
                }
                if self.skip_unit {
                    return Ok(value);
                }
                self.has_units = true;
                if self.cx.bare == BareNumbers::AllOrNone
                    && let Some(want) = self.want
                    && want.dimension() != unit.dimension()
                {
                    return error(
                        ExprErrorKind::WrongQuantity {
                            found: unit.dimension(),
                            want,
                        },
                        tree.span.clone(),
                    );
                }
                Value {
                    si: value.si * unit.factor(),
                    dimension: unit.dimension(),
                }
            }
            Node::Negate(inner) => {
                let value = self.evaluate(inner)?;
                Value {
                    si: -value.si,
                    ..value
                }
            }
            Node::Group(inner) => self.evaluate(inner)?,
            Node::Binary(operator, sides) => self.binary(*operator, sides)?,
            Node::Call(function, arguments) => self.call(tree, *function, arguments)?,
        };
        if !value.si.is_finite() {
            return error(ExprErrorKind::TooLarge, tree.span.clone());
        }
        Ok(value)
    }

    fn binary(&mut self, operator: Operator, sides: &[Tree; 2]) -> Result<Value, ExprError> {
        let [left, right] = sides;
        let span = left.span.start..right.span.end;
        let mut a = self.evaluate(left)?;
        let mut b = self.evaluate(right)?;
        let (si, dimension) = match operator {
            Operator::Add | Operator::Subtract => {
                self.match_units([(left, &mut a), (right, &mut b)])?;
                let b = if operator == Operator::Subtract {
                    -b.si
                } else {
                    b.si
                };
                let sum = a.si + b;
                let noise = sum.abs() <= SUM_NOISE * a.si.abs().max(b.abs());
                (if noise { 0.0 } else { sum }, Some(a.dimension))
            }
            Operator::Multiply => (a.si * b.si, a.dimension.times(b.dimension, 1)),
            Operator::Divide => {
                if b.si == 0.0 {
                    return error(ExprErrorKind::DivideByZero, right.span.clone());
                }
                match right.written_unit() {
                    // `1/8in` is an eighth of an inch. Read strictly it is one
                    // over eight inches, which nobody types this way.
                    Some(unit)
                        if self.cx.bare == BareNumbers::TakeUnit
                            && a.dimension == Dimension::NONE
                            && b.dimension == unit.dimension() =>
                    {
                        let factor = unit.factor();
                        (a.si / (b.si / factor) * factor, Some(b.dimension))
                    }
                    _ => (a.si / b.si, a.dimension.times(b.dimension, -1)),
                }
            }
            Operator::Power => {
                if b.dimension != Dimension::NONE {
                    return error(ExprErrorKind::BadPower, right.span.clone());
                }
                if a.si == 0.0 && b.si < 0.0 {
                    return error(ExprErrorKind::DivideByZero, span);
                }
                let raised = |power: i16| {
                    let power = f64::from(power) * b.si;
                    (power.fract() == 0.0 && power.abs() <= 1000.0).then_some(power as i16)
                };
                let dimension = raised(a.dimension.length)
                    .zip(raised(a.dimension.angle))
                    .map(|(length, angle)| Dimension { length, angle });
                let si = a.si.powf(b.si);
                if si.is_nan() || dimension.is_none() {
                    return error(ExprErrorKind::BadPower, right.span.clone());
                }
                (si, dimension)
            }
        };
        match dimension {
            Some(dimension) => Ok(Value { si, dimension }),
            None => error(ExprErrorKind::BadPower, span),
        }
    }

    /// Make values that meet in a sum alike, giving bare ones the unit of the
    /// others.
    fn match_units<const N: usize>(
        &self,
        mut values: [(&Tree, &mut Value); N],
    ) -> Result<(), ExprError> {
        self.match_all(&mut values)
    }

    fn match_all(&self, values: &mut [(&Tree, &mut Value)]) -> Result<(), ExprError> {
        let Some(dimension) = values
            .iter()
            .map(|(_, value)| value.dimension)
            .find(|dimension| *dimension != Dimension::NONE)
        else {
            return Ok(());
        };
        let takes_unit = self.cx.bare == BareNumbers::TakeUnit
            && (dimension == Dimension::LENGTH || dimension == Dimension::ANGLE);
        for (tree, value) in values {
            if value.dimension == dimension {
                continue;
            }
            if value.dimension == Dimension::NONE && takes_unit {
                **value = self.with_unit(**value, dimension);
            } else {
                return error(
                    ExprErrorKind::MixedSum(dimension, value.dimension),
                    tree.span.clone(),
                );
            }
        }
        Ok(())
    }

    fn call(
        &mut self,
        tree: &Tree,
        function: Function,
        arguments: &[Tree],
    ) -> Result<Value, ExprError> {
        let mut values = arguments
            .iter()
            .map(|argument| self.evaluate(argument))
            .collect::<Result<Vec<_>, _>>()?;
        let first = values[0];
        let name = function.name();
        Ok(match function {
            Function::Abs => Value {
                si: first.si.abs(),
                ..first
            },
            Function::Min | Function::Max => {
                let mut pairs: Vec<_> = arguments.iter().zip(&mut values).collect();
                self.match_all(&mut pairs)?;
                let pick = if function == Function::Min {
                    f64::min
                } else {
                    f64::max
                };
                Value {
                    si: values.iter().map(|value| value.si).fold(values[0].si, pick),
                    ..values[0]
                }
            }
            Function::Round | Function::Floor | Function::Ceil => {
                let step = if let [value, step] = &mut values[..] {
                    self.match_units([(&arguments[0], value), (&arguments[1], step)])?;
                    step.si
                } else {
                    // Whole numbers of what a person reads: millimetres, not
                    // metres, in a millimetre document.
                    match first.dimension {
                        Dimension::NONE => 1.0,
                        Dimension::ANGLE => Units::ANGLE.radians(),
                        Dimension::LENGTH => self.cx.units.length.metres(),
                        _ => return error(ExprErrorKind::PlainStep(name), tree.span.clone()),
                    }
                };
                if step <= 0.0 {
                    return error(ExprErrorKind::StepNotPositive, arguments[1].span.clone());
                }
                let count = values[0].si / step;
                // 0.3 / 0.1 is a hair under 3, and is meant to be 3.
                let near = count.round();
                let count = if (count - near).abs() <= 1.0e-9 * count.abs().max(1.0) {
                    near
                } else {
                    match function {
                        Function::Floor => count.floor(),
                        Function::Ceil => count.ceil(),
                        _ => near,
                    }
                };
                Value {
                    si: count * step,
                    ..values[0]
                }
            }
            Function::Sqrt => {
                let Dimension { length, angle } = first.dimension;
                if length % 2 != 0 || angle % 2 != 0 {
                    return error(ExprErrorKind::BadRoot, tree.span.clone());
                }
                if first.si < 0.0 {
                    return error(ExprErrorKind::NoValue(name), tree.span.clone());
                }
                Value {
                    si: first.si.sqrt(),
                    dimension: Dimension {
                        length: length / 2,
                        angle: angle / 2,
                    },
                }
            }
            Function::Sin | Function::Cos | Function::Tan => {
                let radians = match first.dimension {
                    Dimension::ANGLE => first.si,
                    Dimension::NONE => first.si * Units::ANGLE.radians(),
                    _ => return error(ExprErrorKind::NotAnAngle(name), tree.span.clone()),
                };
                let (sin, cos) = sin_cos(radians);
                Value::plain(match function {
                    Function::Sin => sin,
                    Function::Cos => cos,
                    _ if cos == 0.0 => {
                        return error(ExprErrorKind::NoValue(name), tree.span.clone());
                    }
                    _ => sin / cos,
                })
            }
        })
    }
}

/// Exact at quarter turns, which binary pi just misses: `cos(90)` would come out
/// as 6e-17 rather than 0.
fn sin_cos(radians: f64) -> (f64, f64) {
    let turned = radians / std::f64::consts::FRAC_PI_2;
    let quarters = turned.round();
    // A large angle is only as exact as its last digit.
    let noise = 1.0e-12 + 1.0e-15 * quarters.abs();
    if quarters == 0.0 || (turned - quarters).abs() > noise {
        return radians.sin_cos();
    }
    match quarters.rem_euclid(4.0) as u8 {
        0 => (0.0, 1.0),
        1 => (1.0, 0.0),
        2 => (0.0, -1.0),
        _ => (-1.0, 0.0),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BareNumbers, Dimension, Expression, NameLookup, NameTable, Named, NoNames, ParseContext,
        Quantity, Scoped, Value, check_name, evaluate_all, formula_input_char, measure, names,
        numeric_input_char, parse, parse_with_suffix, split_entry,
    };
    use crate::units::{LengthUnit, Units, edit_text};

    const MM: Units = Units::new(LengthUnit::Millimetre);
    const IN: Units = Units::new(LengthUnit::Inch);

    // The three entry points of the app's own parser, so its tests can be kept
    // here word for word.
    fn legacy(input: &str, want: Quantity) -> Option<f32> {
        parse(input, want, &ParseContext::legacy())
            .ok()
            .map(|parsed| parsed.value as f32)
    }
    fn numeric_value(input: &str) -> Option<f32> {
        legacy(input, Quantity::Number)
    }
    fn distance_value(input: &str) -> Option<f32> {
        legacy(input, Quantity::Length)
    }
    fn angle_value(input: &str) -> Option<f32> {
        legacy(input, Quantity::Angle)
    }
    fn parse_with_units(input: &str, units: &[&str]) -> Option<f32> {
        parse_with_suffix(input, units, &ParseContext::legacy())
            .ok()
            .map(|value| value as f32)
    }

    fn millimetres(input: &str) -> f64 {
        parse(input, Quantity::Length, &ParseContext::new(MM))
            .unwrap_or_else(|error| panic!("{input}: {error}"))
            .value
            * 1000.0
    }

    fn message(input: &str, want: Quantity) -> String {
        parse(input, want, &ParseContext::with_names(MM, &table()))
            .expect_err(input)
            .to_string()
    }

    fn table() -> NameTable {
        [
            ("wall", Value::new(0.003, Quantity::Length)),
            ("gap", Value::new(0.0005, Quantity::Length)),
            ("Count", Value::new(4.0, Quantity::Number)),
            ("tilt", Value::new(30f64.to_radians(), Quantity::Angle)),
        ]
        .into_iter()
        .collect()
    }

    fn close(value: f64, expected: f64) {
        assert!(
            (value - expected).abs() <= expected.abs() * 1.0e-12 + 1.0e-15,
            "{value} is not {expected}"
        );
    }

    #[test]
    fn arithmetic_obeys_precedence_and_rejects_invalid_input() {
        for (input, value) in [
            ("1/8", 0.125),
            ("2+3*4", 14.),
            ("-2*-3", 6.),
            (".25", 0.25),
            (" 2 * (3 + 4) / 7 ", 2.),
            ("-(2+3)*-2", 10.),
            ("1e-3 + 2E-3", 0.003),
            ("(1 + 2) / (4 - 2)", 1.5),
        ] {
            assert_eq!(numeric_value(input), Some(value));
        }
        for input in [
            "", "-", "2/", "1/0", "2..3", "2a", "1e999", "1e", "1e-", "(2+3", "2+3)", "2(3)",
            "1 2", "NaN", "inf", "2cm", "90deg", "1e-50",
        ] {
            assert_eq!(numeric_value(input), None);
        }
    }

    #[test]
    fn distances_convert_units_and_preserve_dimensional_arithmetic() {
        for (input, expected) in [
            ("25mm", 0.025),
            ("2.5 cm", 0.025),
            ("1m/8", 0.125),
            ("(2+3)cm", 0.05),
            ("2 * (3cm + 4mm)", 0.068),
            ("1ft + 6in", 0.4572),
            ("1/8in", 0.003175),
            ("2+3cm", 0.05),
            ("2E2MM", 0.2),
            ("1m / 2m * 4cm", 0.02),
            ("-2.5e-2m", -0.025),
            ("1 / 8", 0.125),
        ] {
            assert!(
                (distance_value(input).unwrap() - expected).abs() < 1e-6,
                "{input}"
            );
        }
        for input in [
            "2rad",
            "90deg",
            "1m + 2",
            "2cm * 3cm",
            "1m / 2m",
            "2mcm",
            "1m / (2cm)",
            "(2cm)m",
        ] {
            assert_eq!(distance_value(input), None, "{input}");
        }
    }

    #[test]
    fn angles_default_to_degrees_but_allow_explicit_radians() {
        for (input, expected) in [
            ("90", std::f32::consts::FRAC_PI_2),
            ("(180 / 2)deg", std::f32::consts::FRAC_PI_2),
            ("1.57079632679rad", std::f32::consts::FRAC_PI_2),
            ("180deg + 1rad", std::f32::consts::PI + 1.),
            ("-2 * 45deg", -std::f32::consts::FRAC_PI_2),
        ] {
            assert!(
                (angle_value(input).unwrap() - expected).abs() < 1e-6,
                "{input}"
            );
        }
        for input in ["1m", "1in", "90deg + 2", "2rad * 3rad"] {
            assert_eq!(angle_value(input), None, "{input}");
        }
    }

    #[test]
    fn numeric_input_supports_every_documented_expression_and_reserves_axes() {
        assert!(
            "(2.5e-3m + 4cm) / 2 90deg 1RAD 6in 1ft"
                .chars()
                .all(numeric_input_char)
        );
        // Copied from a label, or explained by the parser rather than dropped,
        // which would leave 25 of `2,5` and 6 mm of `6"`.
        assert!("−45° 2,5 5'6\" 5′6″ 5’6”".chars().all(numeric_input_char));
        for c in "xyzXYZ;\n".chars() {
            assert!(!numeric_input_char(c));
        }
        assert_eq!(
            numeric_value(&format!("{}1{}", "(".repeat(34), ")".repeat(34))),
            None
        );
        assert_eq!(
            numeric_value(&format!("{}1{}", "(".repeat(32), ")".repeat(32))),
            Some(1.0)
        );
    }

    /// The parsing half of the app's tests for compact inspector text, drawing
    /// fields, feature fields, and light and material values.
    #[test]
    fn every_other_field_of_the_app_reads_the_same() {
        for (text, value) in [("1e-5", 1e-5), ("-1e-12", -1e-12), ("1e8", 1e8)] {
            assert_eq!(numeric_value(text), Some(value));
        }
        assert!((distance_value("25mm").unwrap() - 0.025).abs() < 1.0e-6);
        assert!((angle_value("45").unwrap() - 45f32.to_radians()).abs() < 1.0e-6);
        assert!((distance_value("1ft+6in").unwrap() - 0.4572).abs() < 1.0e-5);
        assert_eq!(distance_value("1ft+6in+"), None);
        assert_eq!(distance_value("1/8in+2mm"), None);
        assert_eq!(distance_value("1"), Some(1.0));
        assert!((angle_value("1.5707964rad").unwrap().to_degrees() - 90.0).abs() < 1.0e-3);
        assert_eq!(parse_with_units("300 W", &["W"]), Some(300.));
        assert_eq!(parse_with_units("300w", &["W"]), Some(300.));
        assert_eq!(parse_with_units("5600K", &["K"]), Some(5600.));
        assert_eq!(parse_with_units("2*150", &["W"]), Some(300.));
        assert_eq!(parse_with_units("45°", &["°", "deg"]), Some(45.));
        assert_eq!(parse_with_units("watts", &["W"]), None);
        assert_eq!(parse_with_units("3 W/m²", &["W/m²", "W/m2"]), Some(3.));
        assert_eq!(parse_with_units("15 %", &["%"]), Some(15.));
        assert_eq!(parse_with_units("380 nm", &["nm"]), Some(380.));
        assert_eq!(parse_with_units("0.38um", &["µm", "um"]), Some(0.38));
        assert_eq!(parse_with_units("1.45", &[]), Some(1.45));
        assert!((distance_value("320cm").unwrap() - 3.2).abs() < 1e-5);
        assert_eq!(distance_value("2.5"), Some(2.5));
        assert_eq!(distance_value("50mm"), Some(0.05));
    }

    #[test]
    fn bare_numbers_take_the_document_unit_where_a_length_is_needed() {
        for (input, expected) in [
            ("20", 20.0),
            ("1m + 2", 1002.0),
            // The unit at the end covers all of it, as in `2+3cm`.
            ("2 + 1m", 3000.0),
            ("1/8in", 3.175),
            ("2+3cm", 50.0),
            ("1/8in + 2mm", 5.175),
            ("2mm + 1/8in + 3/4in", 24.225),
            ("(1/8in + 1/8in) * 2", 12.7),
            // Brackets and signs around all of it change nothing.
            ("(2+3cm)", 50.0),
            ("((2+3cm) )", 50.0),
            ("-(2+3cm)", -50.0),
            ("(1/8in)", 3.175),
            ("-(1/8in)", -3.175),
            // They do hold a unit back from what is outside them.
            ("2+(3cm)", 32.0),
            ("2 * (2+3cm)", 64.0),
            // A fraction is one wherever it stands.
            ("1/8in*2", 6.35),
            ("2*1/8in", 6.35),
            ("1/8in/2", 1.5875),
            ("1cm + 1/8in*2", 16.35),
            ("1cm - 1/8in/2", 8.4125),
            ("1cm - (1/8in)", 6.825),
            ("1cm + 1/-8in", 6.825),
            ("1cm + -(1/8in)", 6.825),
            ("abs(1/8in)", 3.175),
            ("max(1/8in*2, 3)", 6.35),
            ("round(1/8in*2, 1/16in)", 6.35),
            ("sqrt((3/8in)^2 + (4/8in)^2)", 15.875),
            ("3cm * 2cm / (1/2in) * 1cm / 1in", 18.600_037_200_074_4),
            ("3in", 76.2),
            ("3 in", 76.2),
            ("(1m - 2) * 3", 2994.0),
            ("2 * 3 + 1cm", 70.0),
            ("min(1cm, 4)", 4.0),
            ("max(1cm, 4, 2in)", 50.8),
            ("sqrt(3mm * 12mm)", 6.0),
            ("sqrt(16) + 1cm", 50.0),
            ("2^3", 8.0),
            ("-2^2", -4.0),
            ("(3mm)^2 / 1mm", 9.0),
            ("3mm^2 / 1mm", 9.0),
            ("2^3^0", 2.0),
            ("10 * sin(30)", 5.0),
            ("10 * cos(60deg)", 5.0),
            ("10 * tan(0.7853981633974483rad)", 10.0),
            ("2 * pi", std::f64::consts::TAU),
            ("abs(-3)", 3.0),
            ("round(7.3mm)", 7.0),
            ("round(7.3, 0.5)", 7.5),
            ("floor(7.9mm, 0.5)", 7.5),
            ("ceil(1in)", 26.0),
            ("floor(0.3m / 0.1m)", 3.0),
            ("100mm / 2mm", 50.0),
            ("−5", -5.0),
        ] {
            close(millimetres(input), expected);
        }
        let inches = ParseContext::new(IN);
        let length = |text| parse(text, Quantity::Length, &inches).unwrap().value;
        close(length("2"), 0.0508);
        close(length("round(26mm)"), 0.0254);
        close(length("1cm + 1"), 0.0354);
        let angle = |text| parse(text, Quantity::Angle, &inches).unwrap().value;
        close(angle("90°"), std::f64::consts::FRAC_PI_2);
        close(angle("90deg + 2"), 92f64.to_radians());
        close(angle("round(1rad)"), 57f64.to_radians());
        close(angle("1/8rad*2"), 0.25);
        let number = |text| parse(text, Quantity::Number, &inches).unwrap().value;
        close(number("10cm / (1/8in)"), 0.1 / 0.003175);
        close(number("(1/8in) / (1/4cm)"), 1.27);
        // One over a length is still there for whoever means it.
        close(number("10cm * 1/(8in)"), 0.1 / 0.2032);
    }

    #[test]
    fn what_should_be_zero_is_zero() {
        let table = table();
        let cx = ParseContext::with_names(MM, &table);
        for text in [
            "0.3 - 0.2 - 0.1",
            "0.3 - 0.1*3",
            "100 - 99.9 - 0.1",
            "wall - 3",
            "wall/3 - 1",
            "1in - 25.4",
            "10 * cos(90)",
            "10 * cos(-270)",
            "10 * sin(180)",
            "10 * sin(tilt * 6)",
            "10 * sin(36000)",
            "10 * tan(180)",
            "sin(90) - 1",
            "cos(180) + 1",
            "cos(360) - 1",
        ] {
            assert_eq!(
                parse(text, Quantity::Length, &cx).unwrap().value,
                0.0,
                "{text}"
            );
        }
        for text in ["1/(0.3-0.1*3)", "1/cos(90)", "wall/(0.3-0.2-0.1)"] {
            assert_eq!(
                message(text, Quantity::Length),
                "This divides by zero. Change the value after /.",
                "{text}"
            );
        }
        assert!(message("tan(-90)", Quantity::Length).starts_with("tan has no value here."));
        // Small on purpose is not noise.
        for (text, expected) in [
            ("10000 - 9999.999999", 1.0e-6),
            ("1e-9 - 5e-10", 5.0e-10),
            ("sin(1e-9)", 1.0e-9_f64.to_radians()),
            ("sin(180.0001)", -0.0001_f64.to_radians().sin()),
            ("cos(89.9999)", 0.0001_f64.to_radians().sin()),
        ] {
            let value = parse(text, Quantity::Length, &cx).unwrap().value * 1000.0;
            assert!(
                (value - expected).abs() <= expected.abs() * 1.0e-5,
                "{text}: {value}"
            );
        }
    }

    #[test]
    fn names_carry_their_dimension() {
        let table = table();
        let cx = ParseContext::with_names(MM, &table);
        let length = |text: &str| {
            let parsed = parse(text, Quantity::Length, &cx).unwrap();
            assert!(parsed.is_formula, "{text}");
            parsed.value * 1000.0
        };
        close(length("wall"), 3.0);
        close(length("wall*2 + 1"), 7.0);
        close(length("WALL + gap"), 3.5);
        close(length("(wall + gap) * count - 1"), 13.0);
        close(length("count / 8in"), 12.7);
        close(length("wall * sin(tilt)"), 1.5);
        close(length("count"), 4.0);
        close(length("count mm"), 4.0);
        let scalar = |text| parse(text, Quantity::Number, &cx).unwrap().value;
        close(scalar("wall / gap"), 6.0);
        close(scalar("floor((10cm - wall) / (wall + gap)) + 1"), 28.0);
        assert!(!parse("2+3", Quantity::Length, &cx).unwrap().is_formula);
        assert_eq!(
            measure("wall * gap", &cx).unwrap().dimension,
            Dimension {
                length: 2,
                angle: 0
            }
        );
        assert_eq!(
            measure("3", &cx).unwrap(),
            Value::new(3.0, Quantity::Number)
        );
        assert_eq!(measure("3deg", &cx).unwrap().dimension, Dimension::ANGLE);
    }

    #[test]
    fn inner_names_hide_outer_ones() {
        let outer = table();
        let inner: NameTable = [("wall", Value::new(0.01, Quantity::Length))]
            .into_iter()
            .collect();
        let both = Scoped {
            inner: &inner,
            outer: &outer,
        };
        let cx = ParseContext::with_names(MM, &both);
        close(
            parse("wall + gap", Quantity::Length, &cx).unwrap().value,
            0.0105,
        );
        assert_eq!(NoNames.lookup("wall"), None);
    }

    #[test]
    fn errors_say_what_to_do() {
        for (input, expected) in [
            ("", "Type a value, for example 25 or 1/8in."),
            ("  ", "Type a value, for example 25 or 1/8in."),
            ("2,5", "Use a point for decimals, for example 2.5."),
            (
                "1.2.3",
                "1.2.3 is not a number. Use one point, for example 2.5.",
            ),
            ("2 +", "A number is missing here. Add one."),
            ("()", "A number is missing here. Add one."),
            ("(2+3", "Close the bracket with )."),
            ("2+3)", "Remove this ), or add a ( before it."),
            ("2(3)", "Put +, -, * or / between these two values."),
            ("2;", "Remove ;. It has no meaning here."),
            ("6\"", "Write feet and inches as 5ft + 6in."),
            ("5'", "Write feet and inches as 5ft + 6in."),
            ("5'6\"", "Write feet and inches as 5ft + 6in."),
            ("5′6″", "Write feet and inches as 5ft + 6in."),
            ("wall + 6”", "Write feet and inches as 5ft + 6in."),
            (
                "e * 2",
                "e is kept for numbers like 1e3. Use another name, or type 2.71828 for the \
                 constant.",
            ),
            (
                "1/8in * wall",
                "That works out to an area. This field needs a length.",
            ),
            ("mm", "Put a number before mm, for example 1mm."),
            ("sqrt 4", "Put brackets after sqrt, for example sqrt(4)."),
            ("wall mm", "This already has a unit. Remove mm."),
            (
                "2 wall",
                "wall is not a unit. Use mm, cm, m, in, ft, deg or rad, \
                 or put * before it to multiply.",
            ),
            (
                "d9 / 2",
                "Nothing is called d9. Check the spelling, or add it as a parameter.",
            ),
            (
                "log(2)",
                "There is no function called log. Use abs, min, max, round, floor, ceil, sqrt, \
                 sin, cos or tan, or put * before the bracket.",
            ),
            (
                "min(2)",
                "Give min two or more values, for example min(2, 3).",
            ),
            (
                "wall / 0",
                "This divides by zero. Change the value after /.",
            ),
            (
                "wall / (gap - gap)",
                "This divides by zero. Change the value after /.",
            ),
            (
                "wall * 2cm",
                "That works out to an area. This field needs a length.",
            ),
            (
                "90deg",
                "That works out to an angle. This field needs a length.",
            ),
            (
                "wall + 3deg",
                "One side is a length and the other an angle. Use the same kind on both sides.",
            ),
            (
                "wall*wall + 2",
                "One side is an area and the other a plain number. Give both the same unit.",
            ),
            ("round(4, 0)", "Make the step larger than zero."),
            ("sqrt(wall)", "Give sqrt a plain number or an area."),
            (
                "sqrt(-4)",
                "sqrt has no value here. Change what is inside it.",
            ),
            (
                "tan(90)",
                "tan has no value here. Change what is inside it.",
            ),
            ("sin(wall)", "Give sin an angle, for example sin(30deg)."),
            ("1e999", "That number is too large. Use a smaller one."),
            (
                "1e200*1e200",
                "That number is too large. Use a smaller one.",
            ),
            (
                "1e-60",
                "That number is too close to zero. Use 0 or a larger one.",
            ),
        ] {
            assert_eq!(message(input, Quantity::Length), expected, "{input}");
        }
        assert_eq!(
            message("30° + 15'", Quantity::Angle),
            "Write parts of a degree as decimals, for example 30.5."
        );
        assert_eq!(
            message("6\"", Quantity::Number),
            "Remove \". It has no meaning here."
        );
        for (text, expected) in [
            ("6\"", "Write feet and inches as 5ft + 6in."),
            (
                "30° + 15'",
                "Write parts of a degree as decimals, for example 30.5.",
            ),
        ] {
            let error = measure(text, &ParseContext::new(MM)).unwrap_err();
            assert_eq!(error.to_string(), expected);
        }
        assert_eq!(
            check_name("e").unwrap_err(),
            "e is kept for numbers like 1e3. Choose another name."
        );
        assert_eq!(
            message("wall", Quantity::Number),
            "That works out to a length. This field needs a plain number."
        );
        let cx = ParseContext::new(MM);
        let at = |text: &str| parse(text, Quantity::Length, &cx).unwrap_err().at;
        assert_eq!(at("20 + d9*2"), 5..7);
        assert_eq!(at("3 / (2-2)"), 4..9);
        assert_eq!(at("(2 + (3"), 5..6);
    }

    #[test]
    fn long_and_deep_input_is_refused_not_crashed() {
        let cx = ParseContext::new(MM);
        let mut longest = "1+".repeat(127);
        longest.push_str("10");
        assert_eq!(longest.len(), 256);
        close(parse(&longest, Quantity::Length, &cx).unwrap().value, 0.137);
        longest.push('0');
        assert_eq!(
            parse(&longest, Quantity::Length, &cx)
                .unwrap_err()
                .to_string(),
            "Keep formulas to 256 characters."
        );
        for text in [
            "(".repeat(200),
            "2^".repeat(128),
            "-".repeat(256),
            "abs(".repeat(64),
            format!("wall{}", "^1000".repeat(20)),
        ] {
            assert!(parse(&text, Quantity::Length, &cx).is_err());
        }
        let table = table();
        let cx = ParseContext::with_names(MM, &table);
        assert!(measure("(wall^1000)^1000", &cx).is_err());
        // Any bytes at all.
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let alphabet: Vec<char> = "0123456789.eE+-−*/^(),°=_ wallmincftdegrsqxµ²€"
            .chars()
            .collect();
        let mut read = 0;
        for _ in 0..200_000 {
            let mut text = String::new();
            for _ in 0..12 {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                if (state >> 60) == 0 {
                    break;
                }
                text.push(alphabet[(state >> 33) as usize % alphabet.len()]);
            }
            for bare in [BareNumbers::TakeUnit, BareNumbers::AllOrNone] {
                let cx = ParseContext { bare, ..cx };
                match parse(&text, Quantity::Length, &cx) {
                    Ok(parsed) => {
                        assert!((parsed.value as f32).is_finite());
                        read += 1;
                    }
                    Err(error) => {
                        assert!(error.at.end <= text.len());
                        assert!(text.get(error.at.clone()).is_some(), "{text}");
                        assert!(error.to_string().ends_with('.'));
                    }
                }
            }
            for name in names(&text) {
                assert!(text.contains(name));
            }
        }
        assert!(read > 1000, "{read}");
    }

    #[test]
    fn names_are_checked_and_listed() {
        for good in ["wall", "_a1", "Desk_max", "inner", "m3", "d1"] {
            assert_eq!(check_name(good), Ok(()), "{good}");
        }
        for bad in [
            "", "2d", "wall 2", "wéll", "a-b", "mm", "IN", "deg", "pi", "E", "Sin", "min",
        ] {
            let error = check_name(bad).unwrap_err();
            assert!(error.ends_with('.'), "{error}");
        }
        assert!(check_name(&"a".repeat(64)).is_ok());
        assert!(check_name(&"a".repeat(65)).is_err());
        assert_eq!(
            names("wall*2 + max(Gap, WALL) - 3in + 2e3 + pi"),
            ["wall", "Gap"]
        );
        assert_eq!(names("wall + ; (gap"), ["wall", "gap"], "unfinished text");
        assert!(
            "Desk_max = min(2.5, wall)^2 / 3°"
                .chars()
                .all(formula_input_char)
        );
        assert!(!formula_input_char(';') && !formula_input_char('\n'));
    }

    #[test]
    fn entries_can_name_a_parameter() {
        let entry = split_entry(" wall = 2.4 ");
        assert_eq!((entry.name, entry.expression), (Some("wall"), "2.4"));
        let entry = split_entry("=wall*2");
        assert_eq!((entry.name, entry.expression), (None, "wall*2"));
        let entry = split_entry(" 25mm ");
        assert_eq!((entry.name, entry.expression), (None, "25mm"));
    }

    #[test]
    fn renames_and_deletions_rewrite_whole_names_only() {
        let mut formula = Expression::new("wall*2 + wall_2 - Wall", MM);
        assert!(formula.uses("WALL") && !formula.uses("wal"));
        assert_eq!(formula.rename("wall", "side"), Ok(true));
        assert_eq!(formula.text, "side*2 + wall_2 - side");
        assert_eq!(formula.rename("wall", "side"), Ok(false));

        let table = table();
        for (text, expected) in [
            ("wall", "3mm"),
            ("wall*2", "(3mm)*2"),
            ("2 + wall", "2 + (3mm)"),
            ("count/8in", "4/8in"),
            ("wall*count", "(3mm)*count"),
        ] {
            let name = if text.contains("wall") {
                "wall"
            } else {
                "Count"
            };
            for units in [MM, IN] {
                let mut formula = Expression::new(text, units);
                let before = formula.evaluate(Quantity::Length, &table).unwrap();
                assert!(formula.replace_name(name, Quantity::Length, before, &table));
                close(formula.evaluate(Quantity::Length, &table).unwrap(), before);
                if units == MM {
                    assert_eq!(formula.text, expected);
                }
            }
        }
        // Taking the name away would change which numbers the trailing unit
        // covers, so the value is written out instead.
        let mut formula = Expression::new("count + wall/wall + 2in", MM);
        let before = formula.evaluate(Quantity::Length, &table).unwrap();
        formula.replace_name("wall", Quantity::Length, before, &table);
        close(formula.evaluate(Quantity::Length, &table).unwrap(), before);
    }

    #[test]
    fn formulas_stay_short_enough_to_save() {
        let table: NameTable = [("a", Value::new(0.012_345_678, Quantity::Length))]
            .into_iter()
            .collect();
        let sum = "a+".repeat(120);
        let works = Expression::new(&format!("{sum}1"), MM);
        let mut formula = works.clone();
        let error = formula.rename("a", "long_name").unwrap_err();
        assert_eq!(error.to_string(), "Keep formulas to 256 characters.");
        assert_eq!(formula, works, "left as it was");
        let value = works.evaluate(Quantity::Length, &table).unwrap();
        assert!(formula.replace_name("a", Quantity::Length, 7.0, &table));
        assert!(formula.text.len() < 32, "{}", formula.text);
        close(formula.evaluate(Quantity::Length, &NoNames).unwrap(), value);

        // Broken already, so what it kept is all there is to write out.
        let mut broken = Expression::new(&format!("{sum}zzz"), MM);
        assert!(broken.replace_name("a", Quantity::Length, 0.0254, &table));
        assert_eq!(broken.text, "25.4mm");
        // With room for the value, the reason it is broken stays in sight.
        let mut broken = Expression::new("a + zzz", MM);
        assert!(broken.replace_name("a", Quantity::Length, 0.0254, &table));
        assert_eq!(broken.text, "(12.345678mm) + zzz");
    }

    #[test]
    fn a_new_document_unit_never_changes_a_formula() {
        // A formula carries its unit, so there is nothing to convert: bare
        // numbers keep meaning what they meant when it was typed.
        let table = table();
        for (text, millimetres) in [
            ("20 + wall", 23.0),
            ("round(wall + 0.4)", 3.0),
            ("min(wall, 2)", 2.0),
            ("count", 4.0),
            ("25.4", 25.4),
        ] {
            let formula = Expression::new(text, MM);
            let saved = serde_json::to_string(&formula).unwrap();
            let read: Expression = serde_json::from_str(&saved).unwrap();
            close(
                read.evaluate(Quantity::Length, &table).unwrap(),
                millimetres / 1000.0,
            );
        }
        let inches = Expression::new("2 + wall", IN);
        close(
            inches.evaluate(Quantity::Length, &table).unwrap(),
            0.0508 + 0.003,
        );
    }

    fn named<'a>(name: &'a str, expression: &'a Expression, value: f64) -> Named<'a> {
        Named {
            name,
            expression: Some(expression),
            quantity: Quantity::Length,
            value,
        }
    }

    #[test]
    fn a_set_evaluates_in_dependency_order_whatever_order_it_is_listed_in() {
        let expressions = ["b + 1", "c * 2", "3"].map(|text| Expression::new(text, MM));
        for order in [[0, 1, 2], [2, 1, 0], [1, 2, 0], [0, 2, 1]] {
            let items = order.map(|i| named(["a", "b", "c"][i], &expressions[i], 0.0));
            let results = evaluate_all(&items, &NoNames);
            for (i, result) in order.into_iter().zip(results) {
                close(result.unwrap(), [0.007, 0.006, 0.003][i]);
            }
        }
    }

    #[test]
    fn loops_name_every_member_and_keep_values() {
        let texts = [
            ("wall", "gap + 1"),
            ("gap", "wall - 1"),
            ("lip", "wall * 2"),
            ("own", "own + 1"),
            ("a", "b"),
            ("b", "c"),
            ("c", "a + d"),
            ("d", "b"),
            ("free", "9"),
        ];
        let expressions = texts.map(|(_, text)| Expression::new(text, MM));
        let items: Vec<Named> = texts
            .iter()
            .zip(&expressions)
            .map(|((name, _), expression)| named(name, expression, 0.005))
            .collect();
        let results = evaluate_all(&items, &NoNames);
        let messages: Vec<String> = results
            .iter()
            .map(|result| match result {
                Ok(value) => edit_text(*value as f32, MM),
                Err(error) => error.to_string(),
            })
            .collect();
        assert_eq!(
            messages,
            [
                "wall uses gap, and gap uses wall. Change one of them.",
                "gap uses wall, and wall uses gap. Change one of them.",
                "10",
                "own uses itself. Take own out of its own formula.",
                "a uses b, b uses c, and c uses a. Change one of them.",
                "b uses c, c uses a, and a uses b. Change one of them.",
                "c uses a, a uses b, and b uses c. Change one of them.",
                "d uses b, b uses c, and c uses d. Change one of them.",
                "9",
            ]
        );
    }

    #[test]
    fn long_chains_and_long_loops_are_handled() {
        let count = 2_000;
        let names: Vec<String> = (0..count).map(|i| format!("p{i}")).collect();
        let mut expressions: Vec<Expression> = (0..count)
            .map(|i| Expression::new(&format!("p{} + 1", i + 1), MM))
            .collect();
        expressions[count - 1] = Expression::new("1", MM);
        let evaluate = |expressions: &[Expression]| {
            let items: Vec<Named> = names
                .iter()
                .zip(expressions)
                .map(|(name, expression)| named(name, expression, 0.0))
                .collect();
            evaluate_all(&items, &NoNames)
        };
        close(*evaluate(&expressions)[0].as_ref().unwrap(), 2.0);
        expressions[count - 1] = Expression::new("p0", MM);
        assert_eq!(
            evaluate(&expressions)[7].as_ref().unwrap_err().to_string(),
            "p7 uses p8, p8 uses p9, p9 uses p10, and so on back to p7. Change one of them."
        );
    }

    /// Everything a document can hold, tied into loops as badly as it can be.
    #[test]
    fn loops_are_reported_within_a_frame() {
        let names: Vec<String> = (0..500).map(|i| format!("p{i}")).collect();
        let ring: Vec<String> = (0..500)
            .map(|i| format!("p{} + 1", (i + 1) % 500))
            .collect();
        // Eight layers, each of which uses all of the next.
        let layers: Vec<String> = (0..480)
            .map(|i| {
                let next = (i / 60 + 1) % 8 * 60;
                names[next..next + 60].join("+")
            })
            .collect();
        for texts in [ring, layers] {
            let expressions: Vec<Expression> =
                texts.iter().map(|text| Expression::new(text, MM)).collect();
            let items: Vec<Named> = names
                .iter()
                .zip(&expressions)
                .map(|(name, expression)| named(name, expression, 0.0))
                .collect();
            let mut best = std::time::Duration::MAX;
            for _ in 0..10 {
                let started = std::time::Instant::now();
                let results = evaluate_all(&items, &NoNames);
                best = best.min(started.elapsed());
                for result in &results {
                    let message = result.as_ref().unwrap_err().to_string();
                    assert!(message.contains(", and so on back to p"), "{message}");
                }
            }
            assert!(best.as_micros() < 8_300, "{best:?}");
        }
    }

    #[test]
    fn a_missing_name_keeps_the_last_value_for_everything_that_uses_it() {
        let expressions = ["gone * 2", "wall + 1"].map(|text| Expression::new(text, MM));
        let items = [
            named("wall", &expressions[0], 0.003),
            named("lip", &expressions[1], 0.0),
        ];
        let results = evaluate_all(&items, &NoNames);
        assert_eq!(
            results[0]
                .as_ref()
                .unwrap_err()
                .while_kept("Radius", "3 mm"),
            "Radius uses gone, which no longer exists. Kept at 3 mm."
        );
        close(*results[1].as_ref().unwrap(), 0.004);
        let error = parse(
            "wall/0",
            Quantity::Length,
            &ParseContext::with_names(MM, &table()),
        );
        assert_eq!(
            error.unwrap_err().while_kept("Radius", "3 mm"),
            "Radius kept at 3 mm. This divides by zero. Change the value after /."
        );
    }

    #[test]
    fn formulas_save_with_their_unit() {
        let formula = Expression::new(" wall * 2 ", IN);
        let text = serde_json::to_string(&formula).unwrap();
        assert_eq!(text, r#"{"text":"wall * 2","unit":"in"}"#);
        assert_eq!(serde_json::from_str::<Expression>(&text).unwrap(), formula);
    }
}
