//! Shader modules without function calls, for Metal.
//!
//! Apple's GPU compiler (AGXMetalG16X on macOS 27.3, an M4 Pro) generates
//! wrong code for a kernel this large once it keeps some of its functions as
//! calls. Whole lobes, outlines and traversals came out wrong; some builds
//! never finished, and a hung GPU takes the desktop down with it; some
//! crashed the compiler. What stays a call depends on inlining heuristics,
//! so harmless edits moved the damage around. The same kernel with every
//! function inlined is right, and no slower.
//!
//! wgpu cannot ask Metal to inline, so `portable_source` does it first: it
//! expands every call in naga's IR and gives wgpu the result. wgpu still
//! validates it and adds its bounds and loop checks. Other backends compile
//! the WGSL as written; `SUPERSOLID_INLINE_SHADERS=1` expands it there too,
//! to test the expansion against drivers that do not need it.
use std::{borrow::Cow, collections::HashMap};

use naga::{
    Arena, Block, Expression, Function, Handle, Literal, LocalVariable, Module, RayQueryFunction,
    SampleLevel, Scalar, Span, Statement, SwitchCase, Type, TypeInner,
    valid::{Capabilities, ValidationFlags, Validator},
};

/// Expressions one entry point may expand to. The largest is well below it;
/// a custom surface that calls helpers in helpers grows exponentially.
const MAX_EXPRESSIONS: usize = 2_000_000;

/// `source` ready for `device`: without function calls on Metal. A shader
/// that cannot be expanded is an error there, not a risk to take.
pub(crate) fn portable_source(
    device: &wgpu::Device,
    source: String,
) -> anyhow::Result<wgpu::ShaderSource<'static>> {
    let wanted = device.adapter_info().backend == wgpu::Backend::Metal
        || std::env::var("SUPERSOLID_INLINE_SHADERS").is_ok_and(|value| value == "1");
    if wanted {
        match inlined_module(&source) {
            Ok(module) => return Ok(wgpu::ShaderSource::Naga(Cow::Owned(module))),
            // wgpu reports the errors of the text itself, quoting it.
            Err(INVALID) => {}
            Err(reason) => anyhow::bail!("Cannot expand the shader's functions: {reason}"),
        }
    }
    Ok(wgpu::ShaderSource::Wgsl(source.into()))
}

/// What an expansion makes, or why it cannot.
type Expanded<T> = Result<T, &'static str>;

/// The source does not compile.
const INVALID: &str = "the shader does not compile";

/// `source` parsed, checked and expanded.
#[doc(hidden)]
pub fn inlined_module(source: &str) -> Expanded<Module> {
    let mut module = naga::front::wgsl::parse_str(source).map_err(|_| INVALID)?;
    Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .map_err(|_| INVALID)?;
    inline_calls(&mut module)?;
    Ok(module)
}

/// Expands every call in every entry point and removes the functions.
fn inline_calls(module: &mut Module) -> Expanded<()> {
    let bool_type = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Scalar(Scalar::BOOL),
        },
        Span::UNDEFINED,
    );
    let mut entry_points = std::mem::take(&mut module.entry_points);
    for entry in &mut entry_points {
        let mut expander = Expander {
            module,
            bool_type,
            locals: Arena::new(),
            shared: HashMap::new(),
            expressions: Arena::new(),
        };
        let body = expander.entry(&entry.function)?;
        let (locals, expressions) = (expander.locals, expander.expressions);
        entry.function.local_variables = locals;
        entry.function.expressions = expressions;
        entry.function.named_expressions.clear();
        entry.function.body = body;
    }
    module.entry_points = entry_points;
    module.functions = Arena::new();
    Ok(())
}

/// Builds one entry point's function body with its calls expanded.
struct Expander<'a> {
    module: &'a Module,
    bool_type: Handle<Type>,
    locals: Arena<LocalVariable>,
    /// The variables of each function expanded so far. WGSL has no
    /// recursion, so no two calls of a function run at once and all its
    /// copies share one set: traversal stacks take their memory once.
    shared: HashMap<Handle<Function>, Shared>,
    expressions: Arena<Expression>,
}

#[derive(Clone)]
struct Shared {
    locals: Vec<Handle<LocalVariable>>,
    returns: Option<Returns>,
}

/// One function being copied: where its handles went, and how it returns.
struct Frame<'a> {
    function: &'a Function,
    expressions: Vec<Option<Handle<Expression>>>,
    locals: Vec<Handle<LocalVariable>>,
    /// None in the entry point itself, whose returns stay returns.
    returns: Option<Returns>,
}

/// Where an expanded function's early returns leave their value, and the
/// flag they raise for code after a loop, switch or branch to skip itself.
#[derive(Clone, Copy)]
struct Returns {
    value: Option<Handle<LocalVariable>>,
    returned: Handle<LocalVariable>,
}

impl Frame<'_> {
    fn map(&self, handle: Handle<Expression>) -> Expanded<Handle<Expression>> {
        self.expressions[handle.index()].ok_or("an expression is used before it is evaluated")
    }
    fn map_option(
        &self,
        handle: Option<Handle<Expression>>,
    ) -> Expanded<Option<Handle<Expression>>> {
        match handle {
            Some(handle) => self.map(handle).map(Some),
            None => Ok(None),
        }
    }
}

impl<'a> Expander<'a> {
    fn entry(&mut self, function: &'a Function) -> Expanded<Block> {
        let mut frame = Frame {
            function,
            expressions: vec![None; function.expressions.len()],
            locals: self.variables(function),
            returns: None,
        };
        let mut body = Block::new();
        self.declare(&mut frame, None, &mut body)?;
        self.block(&mut frame, &function.body, false, &mut body)?;
        Ok(body)
    }

    /// Expands a call into `out` and returns the handle of its result.
    fn call(
        &mut self,
        function: Handle<Function>,
        arguments: &[Handle<Expression>],
        out: &mut Block,
    ) -> Expanded<Option<Handle<Expression>>> {
        let key = function;
        let function = &self.module.functions[key];
        // Nearly every helper returns once, at its end: its value then is
        // the call's result as it stands.
        let single = match function.body.split_last() {
            Some((Statement::Return { value }, statements))
                if !statements.iter().any(may_return) =>
            {
                Some((*value, statements))
            }
            _ => None,
        };
        let shared = match self.shared.get(&key) {
            Some(shared) => shared.clone(),
            None => {
                let shared = Shared {
                    locals: self.variables(function),
                    returns: single.is_none().then(|| self.returns(function)),
                };
                self.shared.insert(key, shared.clone());
                shared
            }
        };
        let mut frame = Frame {
            function,
            expressions: vec![None; function.expressions.len()],
            locals: shared.locals,
            returns: shared.returns,
        };
        self.declare(&mut frame, Some(arguments), out)?;
        if let Some((value, statements)) = single {
            self.block(&mut frame, statements, false, out)?;
            return frame.map_option(value);
        }
        let returns = shared.returns.expect("set for functions that return early");
        let no = self.append(Expression::Literal(Literal::Bool(false)))?;
        self.store(returns.returned, no, out)?;
        self.block(&mut frame, &function.body, false, out)?;
        match returns.value {
            Some(local) => self.load(local, out).map(Some),
            None => Ok(None),
        }
    }

    fn variable(&mut self, name: Option<String>, ty: Handle<Type>) -> Handle<LocalVariable> {
        let init = None;
        self.locals
            .append(LocalVariable { name, ty, init }, Span::UNDEFINED)
    }

    fn variables(&mut self, function: &Function) -> Vec<Handle<LocalVariable>> {
        let locals = function.local_variables.iter();
        locals
            .map(|(_, local)| self.variable(local.name.clone(), local.ty))
            .collect()
    }

    fn returns(&mut self, function: &Function) -> Returns {
        let name = |suffix: &str| {
            function
                .name
                .as_ref()
                .map(|name| format!("{name}_{suffix}"))
        };
        let result = function.result.as_ref();
        Returns {
            value: result.map(|result| self.variable(name("result"), result.ty)),
            returned: self.variable(name("returned"), self.bool_type),
        }
    }

    /// Copies the expressions that need no evaluation and starts the
    /// function's variables. An expanded function's start afresh at each
    /// call, so they are assigned where the call was.
    fn declare(
        &mut self,
        frame: &mut Frame<'a>,
        arguments: Option<&[Handle<Expression>]>,
        out: &mut Block,
    ) -> Expanded<()> {
        let function = frame.function;
        let mut evaluated = vec![false; function.expressions.len()];
        mark_evaluated(&function.body, &mut evaluated);
        for (handle, expression) in function.expressions.iter() {
            if evaluated[handle.index()] {
                continue;
            }
            let copy = match (expression, arguments) {
                (Expression::FunctionArgument(index), Some(arguments)) => {
                    arguments[*index as usize]
                }
                // One left over from an evaluated expression is unused.
                _ => match self.expression(frame, expression) {
                    Ok(copy) => self.append(copy)?,
                    Err(_) => continue,
                },
            };
            frame.expressions[handle.index()] = Some(copy);
        }
        for (index, (_, local)) in function.local_variables.iter().enumerate() {
            let variable = frame.locals[index];
            if arguments.is_none() {
                if let Some(init) = local.init {
                    let init = self.constant(function, init, None)?;
                    self.locals.get_mut(variable).init = Some(init);
                }
                continue;
            }
            // Ray queries hold no value; every use initializes them.
            if matches!(
                self.module.types[local.ty].inner,
                TypeInner::RayQuery { .. }
            ) {
                continue;
            }
            let value = match local.init {
                Some(init) => self.constant(function, init, Some(out))?,
                None => self.append(Expression::ZeroValue(local.ty))?,
            };
            self.store(variable, value, out)?;
        }
        Ok(())
    }

    /// Copies a variable's constant initial value, evaluated in `out` when
    /// it is to be assigned there.
    fn constant(
        &mut self,
        function: &Function,
        handle: Handle<Expression>,
        mut out: Option<&mut Block>,
    ) -> Expanded<Handle<Expression>> {
        let expression = match &function.expressions[handle] {
            Expression::Compose { ty, components } => {
                let mut copies = Vec::with_capacity(components.len());
                for &component in components {
                    copies.push(self.constant(function, component, out.as_deref_mut())?);
                }
                Expression::Compose {
                    ty: *ty,
                    components: copies,
                }
            }
            Expression::Splat { size, value } => Expression::Splat {
                size: *size,
                value: self.constant(function, *value, out.as_deref_mut())?,
            },
            constant @ (Expression::Literal(_)
            | Expression::Constant(_)
            | Expression::Override(_)
            | Expression::ZeroValue(_)) => return self.append(constant.clone()),
            _ => return Err("a variable starts from an expression the kernels do not use"),
        };
        match out {
            Some(out) => self.emit(expression, out),
            None => self.append(expression),
        }
    }

    fn append(&mut self, expression: Expression) -> Expanded<Handle<Expression>> {
        (self.expressions.len() < MAX_EXPRESSIONS)
            .then(|| self.expressions.append(expression, Span::UNDEFINED))
            .ok_or("the expanded kernel is too large")
    }

    fn store(
        &mut self,
        local: Handle<LocalVariable>,
        value: Handle<Expression>,
        out: &mut Block,
    ) -> Expanded<()> {
        let pointer = self.append(Expression::LocalVariable(local))?;
        out.push(Statement::Store { pointer, value }, Span::UNDEFINED);
        Ok(())
    }

    fn emit(&mut self, expression: Expression, out: &mut Block) -> Expanded<Handle<Expression>> {
        let start = self.expressions.len();
        let handle = self.append(expression)?;
        let range = self.expressions.range_from(start);
        out.push(Statement::Emit(range), Span::UNDEFINED);
        Ok(handle)
    }

    fn load(
        &mut self,
        local: Handle<LocalVariable>,
        out: &mut Block,
    ) -> Expanded<Handle<Expression>> {
        let pointer = self.append(Expression::LocalVariable(local))?;
        self.emit(Expression::Load { pointer }, out)
    }

    /// Copies a block. `breaks` is whether a `break` here leaves a loop or
    /// switch of the function being copied.
    fn block(
        &mut self,
        frame: &mut Frame<'a>,
        block: &'a [Statement],
        breaks: bool,
        out: &mut Block,
    ) -> Expanded<()> {
        for (index, statement) in block.iter().enumerate() {
            let rest = &block[index + 1..];
            // A branch on a feature constant (ShaderFeatures) has one side.
            if let Some(taken) = self.taken(frame.function, statement)
                && (leaves(taken) || !taken.iter().any(may_return))
            {
                self.block(frame, taken, breaks, out)?;
                if leaves(taken) {
                    return Ok(());
                }
                continue;
            }
            let returned = match &frame.returns {
                Some(returns) if may_return(statement) => returns.returned,
                _ => {
                    self.statement(frame, statement, breaks, out)?;
                    continue;
                }
            };
            // An expanded function returns here on some path, which skips
            // what follows. Inside a loop or switch it does so by breaking.
            if breaks {
                self.statement(frame, statement, breaks, out)?;
                if matches!(statement, Statement::Return { .. }) {
                    return Ok(());
                }
                if matches!(statement, Statement::Loop { .. } | Statement::Switch { .. }) {
                    let returned = self.load(returned, out)?;
                    let mut leave = Block::new();
                    leave.push(Statement::Break, Span::UNDEFINED);
                    self.branch(returned, leave, Block::new(), out);
                }
                continue;
            }
            // Elsewhere what follows moves into the branch that goes on.
            if let Statement::If {
                condition,
                accept,
                reject,
            } = statement
            {
                let condition = frame.map(*condition)?;
                let (accept_returns, reject_returns) =
                    (always_returns(accept), always_returns(reject));
                let (mut yes, mut no) = (Block::new(), Block::new());
                if accept_returns && !reject.iter().any(may_return) {
                    self.block(frame, accept, false, &mut yes)?;
                    self.block(frame, reject, false, &mut no)?;
                    self.block(frame, rest, false, &mut no)?;
                    self.branch(condition, yes, no, out);
                    return Ok(());
                }
                if reject_returns && !accept.iter().any(may_return) {
                    self.block(frame, accept, false, &mut yes)?;
                    self.block(frame, rest, false, &mut yes)?;
                    self.block(frame, reject, false, &mut no)?;
                    self.branch(condition, yes, no, out);
                    return Ok(());
                }
            }
            self.statement(frame, statement, breaks, out)?;
            if !rest.is_empty() && !always_returns(std::slice::from_ref(statement)) {
                let returned = self.load(returned, out)?;
                let mut on = Block::new();
                self.block(frame, rest, false, &mut on)?;
                self.branch(returned, Block::new(), on, out);
            }
            return Ok(());
        }
        Ok(())
    }

    /// The side a branch on a constant always takes.
    fn taken(&self, function: &Function, statement: &'a Statement) -> Option<&'a Block> {
        let Statement::If {
            condition,
            accept,
            reject,
        } = statement
        else {
            return None;
        };
        let value = match function.expressions[*condition] {
            Expression::Literal(Literal::Bool(value)) => value,
            Expression::Constant(constant) => {
                let init = self.module.constants[constant].init;
                match self.module.global_expressions[init] {
                    Expression::Literal(Literal::Bool(value)) => value,
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some(if value { accept } else { reject })
    }

    fn branch(
        &mut self,
        condition: Handle<Expression>,
        accept: Block,
        reject: Block,
        out: &mut Block,
    ) {
        out.push(
            Statement::If {
                condition,
                accept,
                reject,
            },
            Span::UNDEFINED,
        );
    }

    /// Copies one statement, of the kinds the kernels use.
    fn statement(
        &mut self,
        frame: &mut Frame<'a>,
        statement: &'a Statement,
        breaks: bool,
        out: &mut Block,
    ) -> Expanded<()> {
        let copy = match statement {
            Statement::Emit(range) => {
                let start = self.expressions.len();
                for handle in range.clone() {
                    let copy = self.expression(frame, &frame.function.expressions[handle])?;
                    frame.expressions[handle.index()] = Some(self.append(copy)?);
                }
                Statement::Emit(self.expressions.range_from(start))
            }
            Statement::Block(block) => {
                let mut copy = Block::new();
                self.block(frame, block, breaks, &mut copy)?;
                Statement::Block(copy)
            }
            Statement::If {
                condition,
                accept,
                reject,
            } => {
                let condition = frame.map(*condition)?;
                let (mut yes, mut no) = (Block::new(), Block::new());
                self.block(frame, accept, breaks, &mut yes)?;
                self.block(frame, reject, breaks, &mut no)?;
                self.branch(condition, yes, no, out);
                return Ok(());
            }
            Statement::Switch { selector, cases } => {
                let selector = frame.map(*selector)?;
                let mut copies = Vec::with_capacity(cases.len());
                for case in cases {
                    let mut body = Block::new();
                    self.block(frame, &case.body, true, &mut body)?;
                    copies.push(SwitchCase {
                        value: case.value,
                        body,
                        fall_through: case.fall_through,
                    });
                }
                Statement::Switch {
                    selector,
                    cases: copies,
                }
            }
            Statement::Loop {
                body,
                continuing,
                break_if,
            } => {
                let (mut body_copy, mut continuing_copy) = (Block::new(), Block::new());
                self.block(frame, body, true, &mut body_copy)?;
                self.block(frame, continuing, true, &mut continuing_copy)?;
                Statement::Loop {
                    body: body_copy,
                    continuing: continuing_copy,
                    break_if: frame.map_option(*break_if)?,
                }
            }
            Statement::Break => Statement::Break,
            Statement::Continue => Statement::Continue,
            Statement::Return { value } => {
                let value = frame.map_option(*value)?;
                let Some(returns) = &frame.returns else {
                    out.push(Statement::Return { value }, Span::UNDEFINED);
                    return Ok(());
                };
                let (local, returned) = (returns.value, returns.returned);
                if let (Some(local), Some(value)) = (local, value) {
                    self.store(local, value, out)?;
                }
                let yes = self.append(Expression::Literal(Literal::Bool(true)))?;
                self.store(returned, yes, out)?;
                if breaks {
                    out.push(Statement::Break, Span::UNDEFINED);
                }
                return Ok(());
            }
            Statement::ControlBarrier(barrier) => Statement::ControlBarrier(*barrier),
            Statement::MemoryBarrier(barrier) => Statement::MemoryBarrier(*barrier),
            Statement::Store { pointer, value } => Statement::Store {
                pointer: frame.map(*pointer)?,
                value: frame.map(*value)?,
            },
            Statement::ImageStore {
                image,
                coordinate,
                array_index,
                value,
            } => Statement::ImageStore {
                image: frame.map(*image)?,
                coordinate: frame.map(*coordinate)?,
                array_index: frame.map_option(*array_index)?,
                value: frame.map(*value)?,
            },
            Statement::Call {
                function,
                arguments,
                result,
            } => {
                let arguments: Expanded<Vec<_>> = arguments.iter().map(|&a| frame.map(a)).collect();
                let value = self.call(*function, &arguments?, out)?;
                if let Some(result) = result {
                    frame.expressions[result.index()] = value;
                }
                return Ok(());
            }
            Statement::RayQuery { query, fun } => Statement::RayQuery {
                query: frame.map(*query)?,
                fun: match fun {
                    RayQueryFunction::Initialize {
                        acceleration_structure,
                        descriptor,
                    } => RayQueryFunction::Initialize {
                        acceleration_structure: frame.map(*acceleration_structure)?,
                        descriptor: frame.map(*descriptor)?,
                    },
                    RayQueryFunction::Proceed { result } => {
                        let copy = self.append(Expression::RayQueryProceedResult)?;
                        frame.expressions[result.index()] = Some(copy);
                        RayQueryFunction::Proceed { result: copy }
                    }
                    RayQueryFunction::GenerateIntersection { hit_t } => {
                        RayQueryFunction::GenerateIntersection {
                            hit_t: frame.map(*hit_t)?,
                        }
                    }
                    RayQueryFunction::ConfirmIntersection => RayQueryFunction::ConfirmIntersection,
                    RayQueryFunction::Terminate => RayQueryFunction::Terminate,
                    RayQueryFunction::Begin => RayQueryFunction::Begin,
                },
            },
            _ => return Err("a statement of a kind the kernels do not use"),
        };
        out.push(copy, Span::UNDEFINED);
        Ok(())
    }

    /// Copies one expression, of the kinds the kernels use, its operands
    /// mapped.
    fn expression(&self, frame: &Frame<'a>, expression: &Expression) -> Expanded<Expression> {
        let map = |handle: &Handle<Expression>| frame.map(*handle);
        let option = |handle: &Option<Handle<Expression>>| frame.map_option(*handle);
        Ok(match expression {
            Expression::Literal(_)
            | Expression::Constant(_)
            | Expression::Override(_)
            | Expression::ZeroValue(_)
            | Expression::GlobalVariable(_)
            | Expression::FunctionArgument(_) => expression.clone(),
            Expression::LocalVariable(local) => {
                Expression::LocalVariable(frame.locals[local.index()])
            }
            Expression::Compose { ty, components } => Expression::Compose {
                ty: *ty,
                components: components.iter().map(map).collect::<Expanded<_>>()?,
            },
            Expression::Access { base, index } => Expression::Access {
                base: map(base)?,
                index: map(index)?,
            },
            Expression::AccessIndex { base, index } => Expression::AccessIndex {
                base: map(base)?,
                index: *index,
            },
            Expression::Splat { size, value } => Expression::Splat {
                size: *size,
                value: map(value)?,
            },
            Expression::Swizzle {
                size,
                vector,
                pattern,
            } => Expression::Swizzle {
                size: *size,
                vector: map(vector)?,
                pattern: *pattern,
            },
            Expression::Load { pointer } => Expression::Load {
                pointer: map(pointer)?,
            },
            Expression::ImageSample {
                image,
                sampler,
                gather,
                coordinate,
                array_index,
                offset,
                level,
                depth_ref,
                clamp_to_edge,
            } => Expression::ImageSample {
                image: map(image)?,
                sampler: map(sampler)?,
                gather: *gather,
                coordinate: map(coordinate)?,
                array_index: option(array_index)?,
                offset: option(offset)?,
                level: match level {
                    SampleLevel::Auto => SampleLevel::Auto,
                    SampleLevel::Zero => SampleLevel::Zero,
                    SampleLevel::Exact(level) => SampleLevel::Exact(map(level)?),
                    SampleLevel::Bias(bias) => SampleLevel::Bias(map(bias)?),
                    SampleLevel::Gradient { x, y } => SampleLevel::Gradient {
                        x: map(x)?,
                        y: map(y)?,
                    },
                },
                depth_ref: option(depth_ref)?,
                clamp_to_edge: *clamp_to_edge,
            },
            Expression::ImageLoad {
                image,
                coordinate,
                array_index,
                sample,
                level,
            } => Expression::ImageLoad {
                image: map(image)?,
                coordinate: map(coordinate)?,
                array_index: option(array_index)?,
                sample: option(sample)?,
                level: option(level)?,
            },
            Expression::ImageQuery { image, query } => Expression::ImageQuery {
                image: map(image)?,
                query: match query {
                    naga::ImageQuery::Size { level } => naga::ImageQuery::Size {
                        level: option(level)?,
                    },
                    naga::ImageQuery::NumLevels => naga::ImageQuery::NumLevels,
                    naga::ImageQuery::NumLayers => naga::ImageQuery::NumLayers,
                    naga::ImageQuery::NumSamples => naga::ImageQuery::NumSamples,
                },
            },
            Expression::Unary { op, expr } => Expression::Unary {
                op: *op,
                expr: map(expr)?,
            },
            Expression::Binary { op, left, right } => Expression::Binary {
                op: *op,
                left: map(left)?,
                right: map(right)?,
            },
            Expression::Select {
                condition,
                accept,
                reject,
            } => Expression::Select {
                condition: map(condition)?,
                accept: map(accept)?,
                reject: map(reject)?,
            },
            Expression::Relational { fun, argument } => Expression::Relational {
                fun: *fun,
                argument: map(argument)?,
            },
            Expression::Math {
                fun,
                arg,
                arg1,
                arg2,
                arg3,
            } => Expression::Math {
                fun: *fun,
                arg: map(arg)?,
                arg1: option(arg1)?,
                arg2: option(arg2)?,
                arg3: option(arg3)?,
            },
            Expression::As { expr, target } => Expression::As {
                expr: map(expr)?,
                target: *target,
            },
            Expression::Bitcast { expr, ty } => Expression::Bitcast {
                expr: map(expr)?,
                ty: *ty,
            },
            Expression::ArrayLength(array) => Expression::ArrayLength(map(array)?),
            Expression::RayQueryGetIntersection { query, committed } => {
                Expression::RayQueryGetIntersection {
                    query: map(query)?,
                    committed: *committed,
                }
            }
            _ => return Err("an expression of a kind the kernels do not use"),
        })
    }
}

/// Marks the expressions a statement evaluates; the rest are constants,
/// arguments and variables, usable anywhere in the function.
fn mark_evaluated(block: &[Statement], evaluated: &mut [bool]) {
    for statement in block {
        match statement {
            Statement::Emit(range) => {
                for handle in range.clone() {
                    evaluated[handle.index()] = true;
                }
            }
            Statement::Block(block) => mark_evaluated(block, evaluated),
            Statement::If { accept, reject, .. } => {
                mark_evaluated(accept, evaluated);
                mark_evaluated(reject, evaluated);
            }
            Statement::Switch { cases, .. } => {
                for case in cases {
                    mark_evaluated(&case.body, evaluated);
                }
            }
            Statement::Loop {
                body, continuing, ..
            } => {
                mark_evaluated(body, evaluated);
                mark_evaluated(continuing, evaluated);
            }
            Statement::Call {
                result: Some(result),
                ..
            }
            | Statement::RayQuery {
                fun: RayQueryFunction::Proceed { result },
                ..
            } => evaluated[result.index()] = true,
            _ => {}
        }
    }
}

/// Whether some path through the statement returns.
fn may_return(statement: &Statement) -> bool {
    match statement {
        Statement::Return { .. } => true,
        Statement::Block(block) => block.iter().any(may_return),
        Statement::If { accept, reject, .. } => {
            accept.iter().any(may_return) || reject.iter().any(may_return)
        }
        Statement::Switch { cases, .. } => {
            cases.iter().any(|case| case.body.iter().any(may_return))
        }
        Statement::Loop { body, .. } => body.iter().any(may_return),
        _ => false,
    }
}

/// Whether nothing after the block runs. False when unsure.
fn leaves(block: &[Statement]) -> bool {
    always_returns(block) || matches!(block.last(), Some(Statement::Break | Statement::Continue))
}

/// Whether every path through the block returns. False when unsure.
fn always_returns(block: &[Statement]) -> bool {
    block.iter().any(|statement| match statement {
        Statement::Return { .. } => true,
        Statement::Block(block) => always_returns(block),
        Statement::If { accept, reject, .. } => always_returns(accept) && always_returns(reject),
        _ => false,
    })
}
