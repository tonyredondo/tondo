//! The values of constant expressions (6.5): what their operators and
//! conversions give when the program runs, wherever they are inside a
//! tuple, a record, a collection or a variant.

use super::*;
use crate::types::FloatTy;
use hir::ExprKind as K;

/// Why an expression has no value in compilation, and where.
pub(super) enum NotConstant {
    /// It is made of what a constant cannot be, as a call.
    Unsupported(Span),
    /// Running it would panic.
    Panics(Span, String),
}

/// The value of a constant expression, of literals, constructors and named
/// functions only. An operation on values of a type parameter, which has no
/// value yet, stays with its operands evaluated.
pub(super) fn evaluate(types: &Types, mut value: hir::Expr) -> Result<hir::Expr, NotConstant> {
    match unsupported(types, &mut value) {
        Some(span) => Err(NotConstant::Unsupported(span)),
        None => value_of(types, value),
    }
}

/// Whether an expression is made of what a constant can be, though
/// evaluating it may panic.
pub(super) fn constant(types: &Types, value: &mut hir::Expr) -> bool {
    unsupported(types, value).is_none()
}

fn unsupported(types: &Types, value: &mut hir::Expr) -> Option<Span> {
    let span = value.span;
    // What an error reported before left in the place of a value.
    if let K::Error = value.kind {
        return None;
    }
    // A closure is a record of its captures here, and a constant only when it
    // is what a function's name stands for, as `String.toUpper` (11.7).
    if types.is_closure(value.ty) && !types.names_function(value.ty) {
        return Some(span);
    }
    match constant_parts(value) {
        Some(parts) => parts.into_iter().find_map(|part| unsupported(types, part)),
        None => Some(span),
    }
}

fn value_of(types: &Types, value: hir::Expr) -> Result<hir::Expr, NotConstant> {
    let hir::Expr { kind, ty, span } = value;
    let each = |items: Vec<hir::Expr>| items.into_iter().map(|item| value_of(types, item)).collect::<Result<_, _>>();
    let fields = |items: Vec<(u32, hir::Expr)>| {
        items.into_iter().map(|(at, item)| Ok((at, value_of(types, item)?))).collect::<Result<_, _>>()
    };
    let kind = match kind {
        K::Float(x) => K::Float(rounded(types, ty, x)),
        K::Aggregate(items) => K::Aggregate(each(items)?),
        K::Array(items) => K::Array(each(items)?),
        K::Set(items) => K::Set(each(items)?),
        K::Record(items) => K::Record(fields(items)?),
        K::Variant(tag, items) => K::Variant(tag, fields(items)?),
        K::Widen(inner) => K::Widen(Box::new(value_of(types, *inner)?)),
        K::Map(entries) => K::Map(
            entries
                .into_iter()
                .map(|(k, v)| Ok((value_of(types, k)?, value_of(types, v)?)))
                .collect::<Result<_, _>>()?,
        ),
        K::Retype(inner) => match value_of(types, *inner)? {
            hir::Expr { kind: K::Int(n), .. } if int_type(types, ty).is_some() => K::Int(n),
            inner => K::Retype(Box::new(inner)),
        },
        K::Convert(inner) => {
            let inner = value_of(types, *inner)?;
            converted(types, &inner, ty, span).unwrap_or(K::Convert(Box::new(inner)))
        }
        K::Fixed(inner) => {
            let inner = value_of(types, *inner)?;
            match (types.kind(ty), inner.kind) {
                // The array that a C array was made from.
                (TyKind::Array(_), K::Fixed(array)) => array.kind,
                (&TyKind::CArray(_, count), kind) => {
                    let given = match &kind {
                        K::Array(items) => items.len(),
                        K::Bytes(bytes) => bytes.len(),
                        _ => count as usize,
                    };
                    if given != count as usize {
                        let problem = format!("a C array of {count} elements is given {given}");
                        return Err(NotConstant::Panics(span, problem));
                    }
                    K::Fixed(Box::new(hir::Expr { kind, ..inner }))
                }
                (_, kind) => K::Fixed(Box::new(hir::Expr { kind, ..inner })),
            }
        }
        K::Unary(op, inner) => {
            let inner = value_of(types, *inner)?;
            let int = int_type(types, ty);
            match (op, &inner.kind) {
                (UnaryOp::Not, K::Bool(value)) => K::Bool(!value),
                (UnaryOp::Neg, K::Float(x)) => K::Float(-x),
                (UnaryOp::Neg, &K::Int(n)) if let Some(int) = int => {
                    K::Int(integer(int, BinOp::Sub, 0, n, int).map_err(|e| NotConstant::Panics(span, e.into()))?)
                }
                (UnaryOp::BitNot, &K::Int(n)) if let Some(int) = int => K::Int(int.wrap(!n)),
                _ => K::Unary(op, Box::new(inner)),
            }
        }
        K::Binary(op, left, right) => {
            let left = value_of(types, *left)?;
            match (op, &left.kind) {
                // The right operand does not run.
                (BinOp::And, K::Bool(false)) | (BinOp::Or, K::Bool(true)) => left.kind,
                (BinOp::And | BinOp::Or, K::Bool(_)) => value_of(types, *right)?.kind,
                (BinOp::And | BinOp::Or, _) => K::Binary(op, Box::new(left), right),
                _ => {
                    let right = value_of(types, *right)?;
                    // The whole shape comes before the first element (10.6).
                    if !matches!(op, BinOp::Eq | BinOp::Ne)
                        && let Some((a, b)) = uneven(&left, &right)
                    {
                        let problem = format!("arrays of lengths {a} and {b} cannot go element by element");
                        return Err(NotConstant::Panics(span, problem));
                    }
                    match operated(types, op, &left, &right, ty, span)? {
                        Some(kind) => kind,
                        None => K::Binary(op, Box::new(left), Box::new(right)),
                    }
                }
            }
        }
        kind => kind,
    };
    Ok(hir::Expr { kind, ty, span })
}

/// The integer type whose values a type's are, a `Byte`'s being `UInt8`'s.
fn int_type(types: &Types, ty: Ty) -> Option<IntTy> {
    match types.kind(types.repr(ty)) {
        TyKind::Int(int) => Some(*int),
        TyKind::Byte => Some(IntTy::U8),
        _ => None,
    }
}

/// A float as its type holds it.
fn rounded(types: &Types, ty: Ty, x: f64) -> f64 {
    match types.kind(types.repr(ty)) {
        TyKind::Float(FloatTy::F32) => x as f32 as f64,
        _ => x,
    }
}

/// A value under the newtypes made of it.
fn plain(value: &hir::Expr) -> &hir::Expr {
    match &value.kind {
        K::Retype(inner) => plain(inner),
        _ => value,
    }
}

/// The lengths of the first two arrays that `left op right` pairs and that
/// differ, however deep.
fn uneven(left: &hir::Expr, right: &hir::Expr) -> Option<(usize, usize)> {
    match (&plain(left).kind, &plain(right).kind) {
        (K::Array(a), K::Array(b)) if a.len() != b.len() => Some((a.len(), b.len())),
        (K::Array(a), K::Array(b)) => a.iter().zip(b).find_map(|(a, b)| uneven(a, b)),
        _ => None,
    }
}

/// `left op right` of two values whose arrays pair, or `None` for values of a type parameter.
fn operated(
    types: &Types,
    op: BinOp,
    left: &hir::Expr,
    right: &hir::Expr,
    ty: Ty,
    span: Span,
) -> Result<Option<K>, NotConstant> {
    if matches!(op, BinOp::Eq | BinOp::Ne) {
        return Ok(equal(left, right).map(|equal| K::Bool(equal == (op == BinOp::Eq))));
    }
    let (left, right) = (plain(left), plain(right));
    // Arithmetic pairs the elements of two arrays, or a number with every
    // element of one (10.6).
    let element = match types.kind(ty) {
        TyKind::Array(element) => *element,
        _ => Ty::ERROR,
    };
    let one = |a: &hir::Expr, b: &hir::Expr| {
        let kind = operated(types, op, a, b, element, span)?;
        let kind = kind.unwrap_or_else(|| K::Binary(op, Box::new(a.clone()), Box::new(b.clone())));
        Ok(hir::Expr { kind, ty: element, span })
    };
    let elements: Option<Result<_, _>> = match (&left.kind, &right.kind) {
        (K::Array(a), K::Array(b)) => Some(a.iter().zip(b).map(|(a, b)| one(a, b)).collect()),
        (K::Array(a), _) => Some(a.iter().map(|a| one(a, right)).collect()),
        (_, K::Array(b)) => Some(b.iter().map(|b| one(left, b)).collect()),
        _ => None,
    };
    if let Some(elements) = elements {
        return elements.map(|elements| Some(K::Array(elements)));
    }
    let order = match (&left.kind, &right.kind) {
        (K::Int(a), K::Int(b)) if int_type(types, left.ty) == Some(IntTy::U128) => {
            Some((*a as u128).cmp(&(*b as u128)))
        }
        (K::Int(a), K::Int(b)) => Some(a.cmp(b)),
        (K::Float(a), K::Float(b)) => a.partial_cmp(b),
        (K::Char(a), K::Char(b)) => Some(a.cmp(b)),
        (K::Str(a), K::Str(b)) => Some(a.cmp(b)),
        _ => return Ok(None),
    };
    match op {
        BinOp::Lt => return Ok(Some(K::Bool(order.is_some_and(|o| o.is_lt())))),
        BinOp::Le => return Ok(Some(K::Bool(order.is_some_and(|o| o.is_le())))),
        BinOp::Gt => return Ok(Some(K::Bool(order.is_some_and(|o| o.is_gt())))),
        BinOp::Ge => return Ok(Some(K::Bool(order.is_some_and(|o| o.is_ge())))),
        _ => {}
    }
    Ok(match (&left.kind, &right.kind) {
        (&K::Int(a), &K::Int(b)) if let (Some(int), Some(of)) = (int_type(types, ty), int_type(types, right.ty)) => {
            Some(K::Int(integer(int, op, a, b, of).map_err(|e| NotConstant::Panics(span, e.into()))?))
        }
        (&K::Float(a), &K::Float(b)) => {
            // Rounded once: a `Float32` computes as one.
            let single = matches!(types.kind(types.repr(ty)), TyKind::Float(FloatTy::F32));
            let (x, y) = (a as f32, b as f32);
            match op {
                BinOp::Add if single => Some(K::Float((x + y) as f64)),
                BinOp::Sub if single => Some(K::Float((x - y) as f64)),
                BinOp::Mul if single => Some(K::Float((x * y) as f64)),
                BinOp::Div if single => Some(K::Float((x / y) as f64)),
                BinOp::Add => Some(K::Float(a + b)),
                BinOp::Sub => Some(K::Float(a - b)),
                BinOp::Mul => Some(K::Float(a * b)),
                BinOp::Div => Some(K::Float(a / b)),
                _ => None,
            }
        }
        _ => None,
    })
}

/// `a op b` in the type `int`, or why running it would panic; `of` is the
/// type of `b`, which for a shift may be another.
fn integer(int: IntTy, op: BinOp, a: i128, b: i128, of: IntTy) -> Result<i128, &'static str> {
    // A `UInt128` computes with its bits as `u128`, every other type exactly.
    let wide = int == IntTy::U128;
    let fits = |n: Option<i128>| match n {
        Some(n) if int.holds(n) => Ok(n),
        _ => Err("the result does not fit in its type"),
    };
    let unsigned = |n: Option<u128>| fits(n.map(|n| n as i128));
    let (x, y) = (a as u128, b as u128);
    let count = if of == IntTy::U128 && b < 0 { -1 } else { b };
    match op {
        BinOp::Add if wide => unsigned(x.checked_add(y)),
        BinOp::Sub if wide => unsigned(x.checked_sub(y)),
        BinOp::Mul if wide => unsigned(x.checked_mul(y)),
        BinOp::Add => fits(a.checked_add(b)),
        BinOp::Sub => fits(a.checked_sub(b)),
        BinOp::Mul => fits(a.checked_mul(b)),
        BinOp::Div | BinOp::Rem if b == 0 => Err("it divides by zero"),
        BinOp::Div if wide => unsigned(Some(x / y)),
        BinOp::Rem if wide => unsigned(Some(x % y)),
        BinOp::Div => fits(a.checked_div(b)),
        BinOp::Rem => Ok(a.checked_rem(b).unwrap_or(0)),
        BinOp::Shl | BinOp::Shr if count < 0 || count >= int.bits() as i128 => Err("the shift count is out of range"),
        BinOp::Shl => Ok(int.wrap(a << count)),
        BinOp::Shr => Ok(if int.signed() { a >> count } else { (x >> count) as i128 }),
        BinOp::BitAnd => Ok(a & b),
        BinOp::BitOr => Ok(a | b),
        BinOp::BitXor => Ok(a ^ b),
        _ => unreachable!("a comparison is no integer"),
    }
}

/// A number converted to `ty`, its value or, when the conversion is
/// checked, its result (18.6); `None` for a value of a type parameter.
fn converted(types: &Types, value: &hir::Expr, ty: Ty, span: Span) -> Option<K> {
    // The variants of `NumericConversionError`.
    const OUT_OF_RANGE: u32 = 0;
    const NOT_FINITE: u32 = 1;
    const NOT_INTEGRAL: u32 = 2;
    let (to, error) = match *types.kind(ty) {
        TyKind::Result(to, error) => (to, Some(error)),
        _ => (ty, None),
    };
    let to_int = int_type(types, to);
    let single = matches!(types.kind(types.repr(to)), TyKind::Float(FloatTy::F32));
    if to_int.is_none() && !matches!(types.kind(types.repr(to)), TyKind::Float(_)) {
        return None;
    }
    let float = |finite: bool, x: f64| if finite && x.is_infinite() { Err(OUT_OF_RANGE) } else { Ok(K::Float(x)) };
    let value = plain(value);
    let result = match (&value.kind, to_int) {
        (&K::Int(n), Some(to)) => {
            let from = int_type(types, value.ty)?;
            let holds = if to == IntTy::U128 { from == to || n >= 0 } else { to.holds_from(from, n) };
            if holds { Ok(K::Int(n)) } else { Err(OUT_OF_RANGE) }
        }
        (&K::Int(n), None) => {
            let wide = int_type(types, value.ty)? == IntTy::U128;
            let x = match (wide, single) {
                (true, true) => n as u128 as f32 as f64,
                (true, false) => n as u128 as f64,
                (false, true) => n as f32 as f64,
                (false, false) => n as f64,
            };
            float(true, x)
        }
        (&K::Float(x), None) => float(x.is_finite(), if single { x as f32 as f64 } else { x }),
        (&K::Float(x), Some(to)) => {
            // `min` and `max + 1` are powers of two, which a float holds.
            let high = 2f64.powi(to.bits() as i32 - to.signed() as i32);
            if !x.is_finite() {
                Err(NOT_FINITE)
            } else if x.trunc() != x {
                Err(NOT_INTEGRAL)
            } else if x < to.min() as f64 || x >= high {
                Err(OUT_OF_RANGE)
            } else if to == IntTy::U128 {
                Ok(K::Int(x as u128 as i128))
            } else {
                Ok(K::Int(x as i128))
            }
        }
        _ => return None,
    };
    let made = |kind, ty| vec![(0, hir::Expr { kind, ty, span })];
    match (result, error) {
        (Ok(kind), None) => Some(kind),
        (Ok(kind), Some(_)) => Some(K::Variant(OK, made(kind, to))),
        (Err(problem), Some(error)) => Some(K::Variant(ERR, made(K::Variant(problem, Vec::new()), error))),
        (Err(_), None) => unreachable!("a conversion that can fail gives a result"),
    }
}

/// The parts of a tuple, a record or a variant in the order declared, with
/// the variant's number.
fn parts(value: &hir::Expr) -> Option<(u32, Vec<&hir::Expr>)> {
    let ordered = |fields: &'_ [(u32, hir::Expr)]| {
        let mut order: Vec<usize> = (0..fields.len()).collect();
        order.sort_by_key(|&i| fields[i].0);
        order
    };
    match &value.kind {
        K::Aggregate(items) => Some((0, items.iter().collect())),
        K::Record(fields) => Some((0, ordered(fields).into_iter().map(|i| &fields[i].1).collect())),
        K::Variant(tag, fields) => Some((*tag, ordered(fields).into_iter().map(|i| &fields[i].1).collect())),
        _ => None,
    }
}

/// Whether two values of one type are equal (8.11), or `None` when one is
/// not known.
fn equal(left: &hir::Expr, right: &hir::Expr) -> Option<bool> {
    let (left, right) = (plain(left), plain(right));
    // Every pair is known, equal or not.
    let all = |pairs: Vec<(&hir::Expr, &hir::Expr)>| {
        let known: Option<Vec<bool>> = pairs.into_iter().map(|(a, b)| equal(a, b)).collect();
        known.map(|known| known.into_iter().all(|equal| equal))
    };
    match (&left.kind, &right.kind) {
        (K::Int(a), K::Int(b)) => Some(a == b),
        (K::Float(a), K::Float(b)) => Some(a == b),
        (K::Char(a), K::Char(b)) => Some(a == b),
        (K::Bool(a), K::Bool(b)) => Some(a == b),
        (K::Str(a), K::Str(b)) => Some(a == b),
        (K::Unit, K::Unit) => Some(true),
        (K::Bytes(a), K::Bytes(b)) => Some(a == b),
        // An embedded file against an array written.
        (K::Bytes(bytes), K::Array(items)) | (K::Array(items), K::Bytes(bytes)) => {
            let written = items.iter().map(|item| match plain(item).kind {
                K::Int(n) => Some(n),
                _ => None,
            });
            let written = written.collect::<Option<Vec<_>>>()?;
            Some(written.len() == bytes.len() && written.iter().zip(bytes.iter()).all(|(&n, &b)| n == b as i128))
        }
        (K::Array(a), K::Array(b)) if a.len() == b.len() => all(a.iter().zip(b).collect()),
        (K::Array(_), K::Array(_)) => Some(false),
        // Two values of a union are of one member, or differ.
        (K::Widen(a), K::Widen(b)) if a.ty != b.ty => Some(false),
        (K::Widen(a), K::Widen(b)) => equal(a, b),
        // Neither the order of the entries counts nor how often one is written.
        (K::Set(a), K::Set(b)) => {
            let keys = |items: &[hir::Expr]| items.iter().map(key).collect::<Option<HashSet<Key>>>();
            Some(keys(a)? == keys(b)?)
        }
        (K::Map(a), K::Map(b)) => {
            let (a, b) = (entries(a)?, entries(b)?);
            if a.len() != b.len() || a.keys().any(|key| !b.contains_key(key)) {
                return Some(false);
            }
            all(a.iter().map(|(key, value)| (*value, b[key])).collect())
        }
        _ => match (parts(left)?, parts(right)?) {
            ((a, _), (b, _)) if a != b => Some(false),
            ((_, a), (_, b)) => all(a.into_iter().zip(b).collect()),
        },
    }
}

/// The entries of a map literal: of two with one key, the last.
fn entries(items: &[(hir::Expr, hir::Expr)]) -> Option<HashMap<Key, &hir::Expr>> {
    items.iter().map(|(k, v)| Some((key(k)?, v))).collect()
}

/// A value of a type that is `Key`, equal to another's of its type when the
/// values are.
#[derive(PartialEq, Eq, Hash)]
pub(super) enum Key {
    Int(i128),
    Char(char),
    Bool(bool),
    Str(String),
    Unit,
    Parts(u32, Vec<Key>),
    Member(Ty, Box<Key>),
}

/// The key a literal's entry is known to have in compilation, if it is.
pub(super) fn constant_key(types: &Types, value: &hir::Expr) -> Option<Key> {
    key(value).or_else(|| key(&evaluate(types, value.clone()).ok()?))
}

fn key(value: &hir::Expr) -> Option<Key> {
    let value = plain(value);
    Some(match &value.kind {
        K::Int(n) => Key::Int(*n),
        K::Char(c) => Key::Char(*c),
        K::Bool(b) => Key::Bool(*b),
        K::Str(text) => Key::Str(text.clone()),
        K::Unit => Key::Unit,
        K::Widen(inner) => Key::Member(inner.ty, Box::new(key(inner)?)),
        _ => {
            let (tag, parts) = parts(value)?;
            Key::Parts(tag, parts.into_iter().map(key).collect::<Option<_>>()?)
        }
    })
}
