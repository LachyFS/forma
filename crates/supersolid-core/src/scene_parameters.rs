//! Working out every formula in a document: the parameters themselves, then
//! the sketch dimensions and feature values that use them.
use crate::expression::{ExprError, NameTable, Named, Quantity, evaluate_accepted};
use crate::part::{edit_features, fields};
use crate::units::{Role, Units, angle, length, length_unit};
use crate::{Feature, FieldKey, ObjectData, Scene, Sketch, SketchId};

/// What [`Scene::evaluate_parameters`] changed, and what it could not.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParameterReport {
    /// Formulas that do not work. What they drive keeps its last good value.
    pub issues: Vec<FormulaIssue>,
    /// Parts with values that are different now. They have a new stamp and
    /// need regenerating.
    pub parts: Vec<u64>,
    /// Sketch objects with driving dimensions that are different now. Their
    /// curves still have the old size: solve each one, then bring the
    /// features that follow it up to date.
    pub sketches: Vec<u64>,
}

/// A formula that does not work, and why.
#[derive(Clone, Debug, PartialEq)]
pub struct FormulaIssue {
    pub source: FormulaSource,
    /// Ready to show, with lengths in the document unit.
    pub message: String,
}

/// Where a formula is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormulaSource {
    Parameter {
        id: u64,
    },
    /// A value of a feature, which may be in a combine tool.
    Feature {
        part: u64,
        feature: u64,
        field: FieldKey,
    },
    /// A dimension of a sketch object.
    Dimension {
        object: u64,
        dimension: SketchId,
    },
}

impl Scene {
    /// Works out every parameter, then every formula on a sketch dimension or
    /// feature value, and stores the results. A formula that fails (a name was
    /// deleted, the result is out of range) leaves its number alone and is
    /// reported, so the model never breaks over one.
    ///
    /// A dimension may use other dimensions of its sketch by name, which come
    /// before parameters of the same name. A sketch embedded in a feature is
    /// not looked at: it is a copy of a sketch object and follows it.
    ///
    /// Results within rounding of the stored number change nothing. Calling
    /// this on a document that is up to date, as after opening one, only
    /// collects the issues.
    pub fn evaluate_parameters(&mut self) -> ParameterReport {
        let mut report = ParameterReport::default();
        for issue in self.parameters.evaluate().issues {
            report.issues.push(FormulaIssue {
                source: FormulaSource::Parameter { id: issue.id },
                message: issue.error.to_string(),
            });
        }
        let names = self.parameters.table();
        for object in &mut self.objects {
            if let ObjectData::Sketch { sketch } = &mut object.data
                && evaluate_dimensions(sketch, object.id, &names, self.units, &mut report.issues)
            {
                report.sketches.push(object.id);
            }
        }
        for part in &mut self.parts {
            let mut changed = false;
            edit_features(&mut part.features, &mut |feature| {
                changed |=
                    evaluate_feature(feature, part.id, &names, self.units, &mut report.issues);
            });
            if changed {
                part.restamp();
                report.parts.push(part.id);
            }
        }
        report
    }
}

/// Whether `new` is `old` give or take rounding of single precision numbers.
fn same(old: f64, new: f64) -> bool {
    (old - new).abs() <= old.abs().max(new.abs()) * 1.0e-6
}

fn kept(value: f32, quantity: Quantity, units: Units) -> String {
    match quantity {
        Quantity::Length => length_unit(value, units, Role::Field),
        Quantity::Angle => angle(value, Role::Field),
        Quantity::Number => length(value, Units::legacy(), Role::Field),
    }
}

/// Returns whether any value changed.
fn evaluate_feature(
    feature: &mut Feature,
    part: u64,
    names: &NameTable,
    units: Units,
    issues: &mut Vec<FormulaIssue>,
) -> bool {
    // Taken out so the feature can be changed while they are read.
    let formulas = std::mem::take(&mut feature.expressions);
    let mut changed = false;
    // Some values limit each other: the head of a hole is wider than the hole.
    // When both grow, the head has to go first, so what is refused is tried
    // again for as long as something else moved.
    let mut waiting: Vec<_> = formulas.iter().collect();
    loop {
        let mut moved = false;
        let mut refused = Vec::new();
        for (key, formula) in waiting {
            let field = key.field();
            // A formula can outlast its value, as when an extrude goes from two
            // sides to one. It works again when the value is back.
            let (Some(quantity), Some(now)) = (field.quantity(), fields::value(feature, field))
            else {
                continue;
            };
            let outcome = match formula.evaluate(quantity, names) {
                Ok(si) => {
                    let new = match quantity {
                        Quantity::Angle => si.to_degrees(),
                        Quantity::Length | Quantity::Number => si,
                    };
                    if same(now.into(), new) {
                        continue;
                    }
                    fields::set(feature, field, new as f32).map_err(Refusal::Range)
                }
                Err(error) => Err(Refusal::Formula(error)),
            };
            match outcome {
                Ok(()) => {
                    // A whole number a hair off, say, comes to what it was.
                    moved |= fields::value(feature, field) != Some(now);
                }
                Err(refusal) => refused.push(((key, formula), now, refusal)),
            }
        }
        changed |= moved;
        if moved && !refused.is_empty() {
            waiting = refused.into_iter().map(|(entry, ..)| entry).collect();
            continue;
        }
        for ((key, _), now, refusal) in refused {
            let Some(quantity) = key.field().quantity() else {
                continue;
            };
            let now = match quantity {
                Quantity::Angle => now.to_radians(),
                Quantity::Length | Quantity::Number => now,
            };
            issues.push(FormulaIssue {
                source: FormulaSource::Feature {
                    part,
                    feature: feature.id,
                    field: *key,
                },
                message: refusal.message(key.field().label(), &kept(now, quantity, units)),
            });
        }
        break;
    }
    feature.expressions = formulas;
    changed
}

/// Why a formula's result was not used.
enum Refusal {
    Formula(ExprError),
    Range(String),
}

impl Refusal {
    fn message(&self, label: &str, kept: &str) -> String {
        match self {
            Self::Formula(error) => error.while_kept(label, kept),
            Self::Range(reason) => format!("{label} kept at {kept}. {reason}."),
        }
    }
}

/// Returns whether a driving dimension changed.
fn evaluate_dimensions(
    sketch: &mut Sketch,
    object: u64,
    names: &NameTable,
    units: Units,
    issues: &mut Vec<FormulaIssue>,
) -> bool {
    if !sketch
        .dimensions
        .iter()
        .any(|dimension| dimension.expression.is_some())
    {
        return false;
    }
    let items: Vec<Named> = sketch
        .dimensions
        .iter()
        .map(|dimension| Named {
            name: &dimension.name,
            // A driven dimension reads the drawing, not a formula.
            expression: dimension.expression.as_ref().filter(|_| !dimension.driven),
            quantity: dimension.kind.quantity(),
            value: dimension.value,
        })
        .collect();
    let results = evaluate_accepted(&items, names, |index, value| {
        sketch.dimensions[index].accepts(value)
    });
    let mut changed = false;
    for (dimension, result) in sketch.dimensions.iter_mut().zip(results) {
        let quantity = dimension.kind.quantity();
        let refusal = match result {
            Ok(value) if same(dimension.value, value) => continue,
            Ok(value) if dimension.accepts(value) => {
                dimension.value = value;
                changed = true;
                continue;
            }
            Ok(_) => Refusal::Range(
                match quantity {
                    Quantity::Angle => "An angle must be at most 360°",
                    _ => "A size must be more than zero and stay on the drawing",
                }
                .into(),
            ),
            Err(error) => Refusal::Formula(error),
        };
        issues.push(FormulaIssue {
            source: FormulaSource::Dimension {
                object,
                dimension: dimension.id,
            },
            message: refusal.message(
                &dimension.name,
                &kept(dimension.value as f32, quantity, units),
            ),
        });
    }
    changed
}
