//! Named parameters: sizes a document gives a name to once and uses anywhere.
//!
//! A parameter keeps its formula beside the number it last worked out to. The
//! number is what everything else reads, so a formula that stops working (a
//! name was deleted, two parameters came to use each other) leaves the model as
//! it was and reports why.
//!
//! This is data and evaluation only. Whoever stores formulas on features and
//! sketch dimensions evaluates them with [`Parameters::table`] as the names.
use crate::expression::{
    ExprError, ExprErrorKind, Expression, MAX_EXPRESSION_BYTES, MAX_NAME_BYTES, NameLookup,
    NameTable, Named, NoNames, ParseContext, Quantity, Value, check_name, evaluate_all, measure,
    names,
};
use crate::units::Units;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// What a parameter holds, which is what a field can hold.
pub type ParameterKind = Quantity;

/// Most parameters in one document.
pub const MAX_PARAMETERS: usize = 500;
/// Longest comment.
pub const MAX_COMMENT_BYTES: usize = 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Parameter {
    pub id: u64,
    /// Unique in the document, ignoring case.
    pub name: String,
    pub expression: Expression,
    pub kind: ParameterKind,
    /// The last good result: metres, radians or a plain number.
    pub value: f64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
}

impl Parameter {
    /// The value with its unit, for the result column: `3 mm`, `45°`, `4`.
    pub fn shown(&self, units: Units) -> String {
        use crate::units::{Role, angle, length_unit};
        match self.kind {
            Quantity::Length => length_unit(self.value as f32, units, Role::Field),
            Quantity::Angle => angle(self.value as f32, Role::Field),
            // Metres show a plain number to five decimals without a factor.
            Quantity::Number => {
                crate::units::length(self.value as f32, Units::legacy(), Role::Field)
            }
        }
    }
}

/// The parameters of a document, in the order they are listed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Parameters(Vec<Parameter>);

/// What an evaluation found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParameterUpdate {
    /// Parameters that keep their last good value, and why.
    pub issues: Vec<ParameterIssue>,
    /// Parameters whose value is different now.
    pub changed: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParameterIssue {
    pub id: u64,
    pub error: ExprError,
}

/// Why an edit was refused. Nothing changed.
#[derive(Clone, Debug, PartialEq)]
pub enum ParameterError {
    /// The formula cannot be used. Carries where in it the trouble is.
    Expression(ExprError),
    /// The name, the comment or the list does not allow it.
    Refused(String),
}

impl std::error::Error for ParameterError {}

impl std::fmt::Display for ParameterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Expression(error) => error.fmt(f),
            Self::Refused(message) => f.write_str(message),
        }
    }
}

impl From<ExprError> for ParameterError {
    fn from(error: ExprError) -> Self {
        Self::Expression(error)
    }
}

/// An edit tried out on a copy of the list.
struct Trial {
    list: Parameters,
    report: ParameterUpdate,
    /// A parameter that worked before and does not after it.
    broke: Option<ParameterIssue>,
}

fn refused<T>(message: impl Into<String>) -> Result<T, ParameterError> {
    Err(ParameterError::Refused(message.into()))
}

impl Parameters {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Parameter> {
        self.0.iter()
    }

    pub fn get(&self, id: u64) -> Option<&Parameter> {
        self.0.iter().find(|parameter| parameter.id == id)
    }

    pub fn by_name(&self, name: &str) -> Option<&Parameter> {
        self.0
            .iter()
            .find(|parameter| parameter.name.eq_ignore_ascii_case(name))
    }

    fn index(&self, id: u64) -> Result<usize, ParameterError> {
        self.0
            .iter()
            .position(|parameter| parameter.id == id)
            .map_or_else(|| refused("That parameter no longer exists."), Ok)
    }

    /// Every name with its current value, for evaluating formulas elsewhere.
    pub fn table(&self) -> NameTable {
        self.0
            .iter()
            .map(|parameter| {
                (
                    parameter.name.as_str(),
                    Value::new(parameter.value, parameter.kind),
                )
            })
            .collect()
    }

    /// The kind a new parameter gets from its first formula: what it works out
    /// to, and a length when it is only a bare number.
    pub fn infer_kind(&self, text: &str, units: Units) -> Result<ParameterKind, ExprError> {
        let table = self.table();
        let value = measure(text, &ParseContext::with_names(units, &table))?;
        [Quantity::Angle, Quantity::Length]
            .into_iter()
            .find(|kind| value.dimension == kind.dimension())
            .or_else(|| {
                (value.dimension == Quantity::Number.dimension()).then_some(
                    if names(text).is_empty() {
                        Quantity::Length
                    } else {
                        Quantity::Number
                    },
                )
            })
            .ok_or(ExprError {
                kind: ExprErrorKind::WrongQuantity {
                    found: value.dimension,
                    want: Quantity::Length,
                },
                at: 0..text.len(),
            })
    }

    fn check_new_name(&self, name: &str, except: Option<u64>) -> Result<(), ParameterError> {
        check_name(name).map_err(ParameterError::Refused)?;
        match self.by_name(name) {
            Some(taken) if Some(taken.id) != except => refused(format!(
                "There is already a parameter called {}. Choose another name.",
                taken.name
            )),
            _ => Ok(()),
        }
    }

    /// Apply an edit to a copy and work out what follows from it.
    fn try_edit(
        &self,
        edit: impl FnOnce(&mut Self) -> Result<(), ParameterError>,
    ) -> Result<Trial, ParameterError> {
        let mut list = self.clone();
        let broken: HashSet<u64> = list.evaluate().issues.iter().map(|i| i.id).collect();
        edit(&mut list)?;
        let mut report = list.evaluate();
        report.changed = self
            .0
            .iter()
            .zip(&list.0)
            .filter(|(before, after)| before.value != after.value || before.kind != after.kind)
            .map(|(before, _)| before.id)
            .collect();
        let broke = report.issues.iter().find(|i| !broken.contains(&i.id));
        Ok(Trial {
            broke: broke.cloned(),
            list,
            report,
        })
    }

    /// Take over an edit of the formula or kind of `id`, unless that no longer
    /// works itself or stopped another one that did.
    fn accept(&mut self, trial: Trial, id: u64) -> Result<ParameterUpdate, ParameterError> {
        let Trial {
            list,
            report,
            broke,
        } = trial;
        if let Some(issue) = report.issues.iter().find(|issue| issue.id == id) {
            return Err(issue.error.clone().into());
        }
        if let Some(issue) = broke {
            let name = list.get(issue.id).map_or("", |p| p.name.as_str());
            return refused(format!("This would break {name}. {}", issue.error));
        }
        *self = list;
        Ok(report)
    }

    /// Add a parameter at the end of the list. Returns its id.
    pub fn add(&mut self, name: &str, text: &str, units: Units) -> Result<u64, ParameterError> {
        let name = name.trim();
        self.check_new_name(name, None)?;
        if self.0.len() >= MAX_PARAMETERS {
            return refused(format!(
                "A document holds up to {MAX_PARAMETERS} parameters. Delete one first."
            ));
        }
        // A formula that names the parameter it defines has no value to start
        // from, so it is reported as the loop it would be.
        if names(text)
            .iter()
            .any(|used| used.eq_ignore_ascii_case(name))
        {
            return Err(ExprError {
                kind: ExprErrorKind::cycle([name]),
                at: 0..text.len(),
            }
            .into());
        }
        let kind = self.infer_kind(text, units)?;
        let expression = Expression::new(text, units);
        let value = expression.evaluate(kind, &self.table())?;
        let id = self.free_id();
        // Formulas left broken by a missing name may have been waiting for
        // this one, and could lead back to it.
        let trial = self.try_edit(|list| {
            list.0.push(Parameter {
                id,
                name: name.to_owned(),
                expression,
                kind,
                value,
                comment: String::new(),
            });
            Ok(())
        })?;
        self.accept(trial, id)?;
        Ok(id)
    }

    /// An id above every other, so one that was deleted is not used again. A
    /// file may hold the largest there is; then the lowest free one has to do.
    fn free_id(&self) -> u64 {
        let largest = self.0.iter().map(|p| p.id).max().unwrap_or(0);
        largest.checked_add(1).unwrap_or_else(|| {
            let taken: HashSet<u64> = self.0.iter().map(|p| p.id).collect();
            (1..=u64::MAX).find(|id| !taken.contains(id)).unwrap_or(1)
        })
    }

    /// Change a formula and everything that follows from it. A formula that
    /// cannot be used, or that would lead back to itself, changes nothing.
    pub fn set_expression(
        &mut self,
        id: u64,
        text: &str,
        units: Units,
    ) -> Result<ParameterUpdate, ParameterError> {
        let index = self.index(id)?;
        let trial = self.try_edit(|list| {
            list.0[index].expression = Expression::new(text, units);
            Ok(())
        })?;
        self.accept(trial, id)
    }

    /// Change what kind of value a parameter is. Its formula has to work out
    /// to that kind, and so does every formula that uses it.
    pub fn set_kind(
        &mut self,
        id: u64,
        kind: ParameterKind,
    ) -> Result<ParameterUpdate, ParameterError> {
        let index = self.index(id)?;
        let trial = self.try_edit(|list| {
            list.0[index].kind = kind;
            Ok(())
        })?;
        self.accept(trial, id)
    }

    pub fn set_comment(&mut self, id: u64, comment: &str) -> Result<(), ParameterError> {
        let index = self.index(id)?;
        let comment = comment.trim();
        if comment.len() > MAX_COMMENT_BYTES || comment.chars().any(char::is_control) {
            return refused(format!(
                "Keep comments to one line of {MAX_COMMENT_BYTES} characters."
            ));
        }
        self.0[index].comment = comment.to_owned();
        Ok(())
    }

    /// Rename a parameter in the list and in every parameter that uses it.
    /// Returns the old name, for [`Expression::rename`] on formulas elsewhere.
    ///
    /// A broken formula may have been waiting for the new name. It starts
    /// working, as it does after [`Self::add`], unless that would stop another.
    pub fn rename(&mut self, id: u64, name: &str) -> Result<String, ParameterError> {
        let index = self.index(id)?;
        let name = name.trim();
        self.check_new_name(name, Some(id))?;
        let old = self.0[index].name.clone();
        let trial = self.try_edit(|list| {
            list.0[index].name = name.to_owned();
            for parameter in &mut list.0 {
                if parameter.expression.rename(&old, name).is_err() {
                    return refused(format!(
                        "The formula of {} would be too long. Choose a shorter name.",
                        parameter.name
                    ));
                }
            }
            Ok(())
        })?;
        if let Some(issue) = trial.broke {
            let broken = self.get(issue.id).map_or("", |p| p.name.as_str());
            return refused(format!(
                "Another formula already uses the name {name}, and this would break {broken}. \
                 Choose another name."
            ));
        }
        *self = trial.list;
        Ok(old)
    }

    /// Delete a parameter. Parameters that used it get its value written out,
    /// so nothing else changes. Take [`Parameters::table`] first to do the same
    /// for formulas elsewhere with [`Expression::replace_name`].
    pub fn remove(&mut self, id: u64) -> Result<Parameter, ParameterError> {
        let index = self.index(id)?;
        let table = self.table();
        let removed = self.0.remove(index);
        for parameter in &mut self.0 {
            parameter.expression.replace_name(
                &removed.name,
                parameter.kind,
                parameter.value,
                &table,
            );
        }
        Ok(removed)
    }

    /// Move a parameter to `to` in the list. The order is only for reading.
    pub fn move_to(&mut self, id: u64, to: usize) -> Result<(), ParameterError> {
        let index = self.index(id)?;
        let parameter = self.0.remove(index);
        self.0.insert(to.min(self.0.len()), parameter);
        Ok(())
    }

    /// Parameters whose formula names `id` directly.
    pub fn used_by(&self, id: u64) -> Vec<u64> {
        let Some(used) = self.get(id) else {
            return Vec::new();
        };
        self.0
            .iter()
            .filter(|parameter| parameter.expression.uses(&used.name))
            .map(|parameter| parameter.id)
            .collect()
    }

    /// Work out every value again, in whatever order the formulas need. A
    /// parameter that fails keeps its last good value, and so does everything
    /// that uses it.
    pub fn evaluate(&mut self) -> ParameterUpdate {
        let items: Vec<Named> = self
            .0
            .iter()
            .map(|parameter| Named {
                name: &parameter.name,
                expression: Some(&parameter.expression),
                quantity: parameter.kind,
                value: parameter.value,
            })
            .collect();
        let results = evaluate_all(&items, &NoNames);
        let mut report = ParameterUpdate::default();
        for (parameter, result) in self.0.iter_mut().zip(results) {
            match result {
                Ok(value) if value != parameter.value => {
                    parameter.value = value;
                    report.changed.push(parameter.id);
                }
                Ok(_) => {}
                Err(error) => report.issues.push(ParameterIssue {
                    id: parameter.id,
                    error,
                }),
            }
        }
        report
    }

    /// Bytes held outside the list itself, for undo memory budgets.
    pub fn approximate_bytes(&self) -> usize {
        self.0
            .iter()
            .map(|p| {
                size_of::<Parameter>() + p.name.len() + p.expression.text.len() + p.comment.len()
            })
            .sum()
    }

    /// Check a list read from a file. Formulas may be broken (they report when
    /// evaluated), but names, ids and values have to be usable.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.0.len() <= MAX_PARAMETERS,
            "Scene has more than {MAX_PARAMETERS} parameters"
        );
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        for parameter in &self.0 {
            let name = &parameter.name;
            ensure!(
                name.len() <= MAX_NAME_BYTES && check_name(name).is_ok(),
                "Parameter {} has an unusable name",
                parameter.id
            );
            ensure!(
                parameter.id != 0 && ids.insert(parameter.id),
                "Parameter {name} repeats an id"
            );
            ensure!(
                names.insert(name.to_ascii_lowercase()),
                "Two parameters are called {name}"
            );
            ensure!(
                (parameter.value as f32).is_finite(),
                "Parameter {name} has no finite value"
            );
            ensure!(
                parameter.expression.text.len() <= MAX_EXPRESSION_BYTES,
                "The formula of parameter {name} is too long"
            );
            ensure!(
                parameter.comment.len() <= MAX_COMMENT_BYTES
                    && !parameter.comment.chars().any(char::is_control),
                "The comment of parameter {name} is too long or not plain text"
            );
        }
        Ok(())
    }
}

impl NameLookup for Parameters {
    fn lookup(&self, name: &str) -> Option<Value> {
        self.by_name(name)
            .map(|parameter| Value::new(parameter.value, parameter.kind))
    }
}

impl<'a> IntoIterator for &'a Parameters {
    type Item = &'a Parameter;
    type IntoIter = std::slice::Iter<'a, Parameter>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_PARAMETERS, Parameters};
    use crate::expression::{Expression, Quantity};
    use crate::units::{LengthUnit, Units};

    const MM: Units = Units::new(LengthUnit::Millimetre);
    const IN: Units = Units::new(LengthUnit::Inch);

    fn list(entries: &[(&str, &str)]) -> Parameters {
        let mut parameters = Parameters::default();
        for (name, text) in entries {
            parameters.add(name, text, MM).unwrap();
        }
        parameters
    }

    fn shown(parameters: &Parameters) -> Vec<String> {
        parameters.iter().map(|p| p.shown(MM)).collect()
    }

    fn id(parameters: &Parameters, name: &str) -> u64 {
        parameters.by_name(name).unwrap().id
    }

    /// The desk hook of the design notes: every size follows from three.
    fn hook() -> Parameters {
        list(&[
            ("desk_max", "17.5"),
            ("board", "2.4"),
            ("gap", "0.2"),
            ("opening", "desk_max + 0.6"),
            ("height", "opening + board*2 + gap"),
            ("ratio", "height / board"),
            ("lean", "3deg"),
            ("slots", "floor(ratio)"),
        ])
    }

    #[test]
    fn kinds_come_from_the_first_formula() {
        let parameters = hook();
        assert_eq!(
            shown(&parameters),
            [
                "17.5 mm", "2.4 mm", "0.2 mm", "18.1 mm", "23.1 mm", "9.625", "3°", "9"
            ]
        );
        assert_eq!(parameters.infer_kind("2°", MM), Ok(Quantity::Angle));
        assert_eq!(parameters.infer_kind("1in", MM), Ok(Quantity::Length));
        assert_eq!(parameters.infer_kind("1/8in*2", MM), Ok(Quantity::Length));
        assert_eq!(parameters.infer_kind("2 * 3", MM), Ok(Quantity::Length));
        assert_eq!(parameters.infer_kind("slots * 2", MM), Ok(Quantity::Number));
        assert_eq!(
            parameters
                .infer_kind("board * board", MM)
                .unwrap_err()
                .to_string(),
            "That works out to an area. This field needs a length."
        );
    }

    #[test]
    fn one_edit_updates_everything_that_follows() {
        let mut parameters = hook();
        let before = parameters.clone();
        let desk = id(&parameters, "desk_max");
        let report = parameters.set_expression(desk, "25", MM).unwrap();
        assert!(report.issues.is_empty());
        let changed: Vec<&str> = report
            .changed
            .iter()
            .map(|&id| parameters.get(id).unwrap().name.as_str())
            .collect();
        assert_eq!(changed, ["desk_max", "opening", "height", "ratio", "slots"]);
        assert_eq!(parameters.by_name("height").unwrap().shown(MM), "30.6 mm");
        // The same value written another way changes no value.
        let report = parameters.set_expression(desk, "2.5cm", MM).unwrap();
        assert!(report.changed.is_empty());
        parameters.set_expression(desk, "17.5", MM).unwrap();
        assert_eq!(parameters, before);
        assert_eq!(parameters.evaluate(), Default::default());
    }

    #[test]
    fn refused_edits_change_nothing_and_say_why() {
        let mut parameters = hook();
        let before = parameters.clone();
        let [desk, board, lean] = ["desk_max", "board", "lean"].map(|name| id(&parameters, name));
        for (text, message) in [
            (
                "height + 1",
                "desk_max uses height, height uses opening, and opening uses desk_max. \
                 Change one of them.",
            ),
            (
                "Desk_max",
                "desk_max uses itself. Take desk_max out of its own formula.",
            ),
            (
                "nothing",
                "Nothing is called nothing. Check the spelling, or add it as a parameter.",
            ),
            (
                "3deg",
                "That works out to an angle. This field needs a length.",
            ),
            ("2 +", "A number is missing here. Add one."),
        ] {
            let error = parameters.set_expression(desk, text, MM).unwrap_err();
            assert_eq!(error.to_string(), message);
        }
        assert_eq!(
            parameters
                .set_expression(board, "0", MM)
                .unwrap_err()
                .to_string(),
            "This would break ratio. This divides by zero. Change the value after /."
        );
        assert_eq!(
            parameters
                .set_kind(board, Quantity::Number)
                .unwrap_err()
                .to_string(),
            "This would break ratio. That works out to a length. This field needs a plain number."
        );
        assert_eq!(
            parameters
                .set_kind(lean, Quantity::Length)
                .unwrap_err()
                .to_string(),
            "That works out to an angle. This field needs a length."
        );
        for (name, text, message) in [
            (
                "Board",
                "3",
                "There is already a parameter called board. Choose another name.",
            ),
            ("mm", "3", "mm is a unit. Choose another name."),
            (
                "lip",
                "lip + 1",
                "lip uses itself. Take lip out of its own formula.",
            ),
            (
                "2x",
                "3",
                "Start a name with a letter, then use letters, digits and _.",
            ),
        ] {
            assert_eq!(
                parameters.add(name, text, MM).unwrap_err().to_string(),
                message
            );
        }
        assert_eq!(parameters, before);
        assert_eq!(
            parameters.rename(999, "x").unwrap_err().to_string(),
            "That parameter no longer exists."
        );
    }

    #[test]
    fn a_broken_file_keeps_its_values_and_can_be_repaired() {
        let mut parameters = hook();
        // As a file could hold it: opening and height use each other.
        parameters.0[3].expression = Expression::new("height - 5", MM);
        parameters.0[0].value = 0.02;
        parameters.validate().unwrap();
        let report = parameters.evaluate();
        assert_eq!(report.changed, [1]);
        let messages: Vec<String> = report
            .issues
            .iter()
            .map(|issue| issue.error.to_string())
            .collect();
        assert_eq!(
            messages,
            [
                "opening uses height, and height uses opening. Change one of them.",
                "height uses opening, and opening uses height. Change one of them."
            ]
        );
        assert_eq!(parameters.by_name("height").unwrap().shown(MM), "23.1 mm");
        // An unrelated edit still works, and so does the one that repairs it.
        parameters.set_expression(3, "0.3", MM).unwrap();
        let report = parameters.set_expression(4, "desk_max + 0.6", MM).unwrap();
        assert!(report.issues.is_empty());
        assert_eq!(parameters.by_name("height").unwrap().shown(MM), "23.2 mm");
    }

    #[test]
    fn a_missing_name_can_be_added_back() {
        let mut parameters = list(&[("wall", "3"), ("lip", "wall * 2")]);
        parameters.0.remove(0);
        assert_eq!(parameters.evaluate().issues.len(), 1);
        assert_eq!(
            parameters.add("wall", "lip", MM).unwrap_err().to_string(),
            "wall uses lip, and lip uses wall. Change one of them."
        );
        parameters.add("wall", "4", MM).unwrap();
        assert_eq!(shown(&parameters), ["8 mm", "4 mm"]);
    }

    #[test]
    fn renaming_and_deleting_keep_every_value() {
        let mut parameters = hook();
        let before = shown(&parameters);
        let board = id(&parameters, "board");
        assert_eq!(parameters.used_by(board).len(), 2);
        assert_eq!(parameters.rename(board, " Wall ").unwrap(), "board");
        assert_eq!(
            parameters.by_name("height").unwrap().expression.text,
            "opening + Wall*2 + gap"
        );
        assert!(parameters.evaluate().issues.is_empty());
        assert_eq!(shown(&parameters), before);
        // A change of case alone is a rename too.
        parameters.rename(board, "wall").unwrap();

        let mut outside = Expression::new("wall / 2 + 1", MM);
        let table = parameters.table();
        let value = outside.evaluate(Quantity::Length, &table).unwrap();
        let removed = parameters.remove(board).unwrap();
        assert!(outside.replace_name(&removed.name, Quantity::Length, value, &table));
        assert_eq!(outside.text, "(2.4mm) / 2 + 1");
        assert_eq!(
            outside.evaluate(Quantity::Length, &parameters.table()),
            Ok(value)
        );
        assert_eq!(
            parameters.by_name("height").unwrap().expression.text,
            "opening + (2.4mm)*2 + gap"
        );
        let report = parameters.evaluate();
        assert!(report.issues.is_empty() && report.changed.is_empty());
        assert_eq!(parameters.len(), before.len() - 1);
    }

    #[test]
    fn a_rename_that_would_break_something_is_refused() {
        // As a file could hold it: `a` lost the parameter it used.
        let mut parameters = list(&[("gone", "3"), ("a", "gone + 1"), ("b", "a * 2")]);
        parameters.0.remove(0);
        assert_eq!(parameters.evaluate().issues.len(), 1);
        let before = parameters.clone();
        let b = id(&parameters, "b");
        assert_eq!(
            parameters.rename(b, "gone").unwrap_err().to_string(),
            "Another formula already uses the name gone, and this would break b. \
             Choose another name."
        );
        assert_eq!(parameters, before);
        // Anything else may take the name, and `a` works again.
        parameters.add("c", "10", MM).unwrap();
        let c = id(&parameters, "c");
        assert_eq!(parameters.rename(c, "gone").unwrap(), "c");
        assert_eq!(parameters.evaluate(), Default::default());
        assert_eq!(shown(&parameters), ["11 mm", "22 mm", "10 mm"]);
        // A parameter that is broken itself can still be renamed.
        let mut broken = before.clone();
        let a = id(&broken, "a");
        assert_eq!(broken.rename(a, "lip").unwrap(), "a");
        assert_eq!(broken.by_name("b").unwrap().expression.text, "lip * 2");
    }

    #[test]
    fn a_new_name_cannot_make_another_formula_fail() {
        let mut parameters = list(&[("gone", "3"), ("a", "gone + 1"), ("b", "a / (a - 11)")]);
        parameters.0.remove(0);
        let before = parameters.clone();
        assert_eq!(
            parameters.add("gone", "10", MM).unwrap_err().to_string(),
            "This would break b. This divides by zero. Change the value after /."
        );
        assert_eq!(parameters, before);
    }

    #[test]
    fn formulas_never_outgrow_a_file() {
        let sum = "a+".repeat(120);
        let mut parameters = list(&[("a", "12.345678"), ("long", &format!("{sum}1"))]);
        let a = id(&parameters, "a");
        let before = parameters.clone();
        assert_eq!(
            parameters
                .rename(a, "a_much_longer_name")
                .unwrap_err()
                .to_string(),
            "The formula of long would be too long. Choose a shorter name."
        );
        assert_eq!(parameters, before);
        // Broken for another reason as well, so there is only the kept value.
        parameters.0[1].expression.text = format!("{sum}zzz");
        assert_eq!(parameters.evaluate().issues.len(), 1);
        let kept = parameters.by_name("long").unwrap().shown(MM);
        parameters.remove(a).unwrap();
        parameters.validate().unwrap();
        assert_eq!(parameters.evaluate().issues, []);
        assert_eq!(parameters.by_name("long").unwrap().shown(MM), kept);
    }

    #[test]
    fn the_largest_id_in_a_file_does_not_wrap_around() {
        let mut parameters = list(&[("wall", "3"), ("lip", "4")]);
        parameters.0[1].id = u64::MAX;
        parameters.validate().unwrap();
        assert_eq!(parameters.add("gap", "1", MM), Ok(2));
        assert_eq!(parameters.add("rim", "gap", MM), Ok(3));
        parameters.validate().unwrap();
    }

    #[test]
    fn a_new_document_unit_keeps_every_value() {
        let mut parameters = hook();
        let before = parameters.clone();
        // Typed after the document switched to inches, beside millimetre rows.
        parameters.add("lip", "board + 1", IN).unwrap();
        assert_eq!(parameters.by_name("lip").unwrap().shown(MM), "27.8 mm");
        assert_eq!(parameters.evaluate(), Default::default());
        for (a, b) in before.iter().zip(&parameters) {
            assert_eq!(a, b);
        }
    }

    #[test]
    fn parameters_save_as_a_plain_list() {
        let mut parameters = list(&[("wall", "3"), ("lip", "wall*2")]);
        parameters.set_comment(1, "Printed wall").unwrap();
        let text = serde_json::to_string(&parameters).unwrap();
        assert_eq!(
            text,
            concat!(
                r#"[{"id":1,"name":"wall","expression":{"text":"3","unit":"mm"},"#,
                r#""kind":"length","value":0.003,"comment":"Printed wall"},"#,
                r#"{"id":2,"name":"lip","expression":{"text":"wall*2","unit":"mm"},"#,
                r#""kind":"length","value":0.006}]"#
            )
        );
        assert_eq!(
            serde_json::from_str::<Parameters>(&text).unwrap(),
            parameters
        );
        assert!(parameters.set_comment(1, "two\nlines").is_err());
        parameters.move_to(2, 0).unwrap();
        assert_eq!(parameters.iter().next().unwrap().name, "lip");
        assert!(parameters.approximate_bytes() > 200);
    }

    #[test]
    fn files_with_unusable_lists_are_refused() {
        let good = list(&[("wall", "3"), ("lip", "wall*2")]);
        good.validate().unwrap();
        type Damage = fn(&mut Parameters);
        let damage: [(Damage, &str); 6] = [
            (|p| p.0[1].name = "Wall".into(), "Two parameters"),
            (|p| p.0[1].id = 1, "repeats an id"),
            (|p| p.0[1].id = 0, "repeats an id"),
            (|p| p.0[1].value = f64::NAN, "no finite value"),
            (|p| p.0[1].name = "sin".into(), "unusable name"),
            (|p| p.0[1].expression.text = "1".repeat(257), "too long"),
        ];
        for (damage, message) in damage {
            let mut bad = good.clone();
            damage(&mut bad);
            let error = bad.validate().unwrap_err().to_string();
            assert!(error.contains(message), "{error}");
        }
    }

    #[test]
    fn the_list_has_a_limit() {
        let mut parameters = Parameters::default();
        for i in 0..MAX_PARAMETERS {
            parameters.0.push(super::Parameter {
                id: i as u64 + 1,
                name: format!("p{i}"),
                expression: Expression::new("1", MM),
                kind: Quantity::Length,
                value: 0.001,
                comment: String::new(),
            });
        }
        parameters.validate().unwrap();
        assert_eq!(
            parameters.add("more", "1", MM).unwrap_err().to_string(),
            "A document holds up to 500 parameters. Delete one first."
        );
    }
}
