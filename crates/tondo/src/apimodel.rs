//! What a public declaration asks of who uses it and gives them, with every
//! name resolved: what `tondo api --diff` compares (toolchain 7.3). The
//! checker makes it (`check::public`) from the signatures it resolved, as the
//! text of a declaration names a type by its last name, by an alias or not
//! at all.

use std::collections::{BTreeMap, BTreeSet};

/// One thing that is so of a declaration.
#[derive(Clone, Debug, PartialEq)]
pub enum Fact {
    /// Who uses the declaration relies on it as it is, as the type of a
    /// parameter: another breaks them.
    Is(String),
    /// What is as its author wrote it, as the arguments of an annotation:
    /// `Is`, but none of its words is a path from another package.
    Written(String),
    /// Whether they may leave it out, as an argument with a default.
    May(bool),
    /// What a type parameter must be: what its declaration says, and what
    /// only the body needs (language 16.13).
    Bounds { written: BTreeSet<String>, needed: BTreeSet<String> },
    /// What a type can do, as `Key`: what its type parameters must be for
    /// that, or `None` when it cannot whatever they are.
    Can(Option<BTreeSet<String>>),
    /// The features of the processor that a call needs (toolchain 7.8).
    Needs(BTreeSet<String>),
}

/// A public declaration as others see it: its facts by what each is of, as
/// `parameter 0`. No fact names what is private: that a type lost `Key` is
/// one, and the field that took it is not (language 7.6).
#[derive(Clone, Debug, Default)]
pub struct Declared {
    pub facts: BTreeMap<String, Fact>,
    /// What an `impl` is of, its trait and its target, which no other is of.
    pub is: Option<String>,
    /// The type or the trait that it declares, or belongs to as a method.
    pub of: Option<String>,
    /// The types and the traits that its facts name, by their whole paths.
    pub names: BTreeSet<String>,
}

/// What a change is to who uses the declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    None,
    /// They still compile.
    Kept,
    Breaks,
}

impl Declared {
    /// Every path in it as `path` gives it.
    pub fn renamed(self, path: &impl Fn(&str) -> String) -> Declared {
        let set = |words: BTreeSet<String>| words.iter().map(|word| path(word)).collect();
        let fact = |fact| match fact {
            Fact::Is(is) => Fact::Is(path(&is)),
            Fact::Bounds { written, needed } => Fact::Bounds { written: set(written), needed: set(needed) },
            Fact::Can(can) => Fact::Can(can.map(set)),
            fact => fact,
        };
        Declared {
            facts: self.facts.into_iter().map(|(of, found)| (path(&of), fact(found))).collect(),
            is: self.is.map(|is| path(&is)),
            of: self.of.map(|of| path(&of)),
            names: set(self.names),
        }
    }

    /// What changed since `old`. What bodies need counts when `whole`: a
    /// program with errors does not say all of it.
    pub fn since(&self, old: &Declared, whole: bool) -> Change {
        let places: BTreeSet<&String> = self.facts.keys().chain(old.facts.keys()).collect();
        let changes = places.into_iter().map(|place| match (old.facts.get(place), self.facts.get(place)) {
            (Some(was), Some(is)) => is.since(was, whole),
            // A type that another implementation gave something new.
            (None, Some(Fact::Can(_))) => Change::None,
            (Some(Fact::Can(can)), None) if can.is_none() => Change::None,
            _ => Change::Breaks,
        });
        changes.max().unwrap_or(Change::None)
    }
}

impl Fact {
    fn since(&self, old: &Fact, whole: bool) -> Change {
        let breaks = match (old, self) {
            (Fact::May(was), Fact::May(is)) if was != is => {
                return if *is { Change::Kept } else { Change::Breaks };
            }
            (Fact::Bounds { written: was, needed: needing }, Fact::Bounds { written, needed }) => match whole {
                // Whoever says it, a bound is the same one.
                true => was.union(needing).ne(written.union(needed)),
                false => was != written,
            },
            (Fact::Can(was), Fact::Can(is)) => match (was, is) {
                (Some(was), Some(is)) => !is.is_subset(was),
                (Some(_), None) => true,
                (None, _) => false,
            },
            (Fact::Needs(was), Fact::Needs(is)) => whole && !is.is_subset(was),
            _ => old != self,
        };
        if breaks { Change::Breaks } else { Change::None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(words: &[&str]) -> BTreeSet<String> {
        words.iter().map(|word| word.to_string()).collect()
    }

    fn one(fact: Fact) -> Declared {
        Declared { facts: [("here".to_string(), fact)].into(), ..Declared::default() }
    }

    #[test]
    fn a_change_breaks_unless_who_uses_it_compiles() {
        let can = |needs: Option<&[&str]>| Fact::Can(needs.map(set));
        let bounds = |written: &[&str], needed: &[&str]| Fact::Bounds { written: set(written), needed: set(needed) };
        let needs = |features: &[&str]| Fact::Needs(set(features));
        for (old, new, whole, change) in [
            (Fact::Is("Int".into()), Fact::Is("Int".into()), true, Change::None),
            (Fact::Is("Int".into()), Fact::Is("String".into()), true, Change::Breaks),
            (Fact::May(true), Fact::May(false), true, Change::Breaks),
            (Fact::May(false), Fact::May(true), true, Change::Kept),
            (can(Some(&[])), can(None), true, Change::Breaks),
            (can(Some(&[])), can(Some(&["#0: Key"])), true, Change::Breaks),
            (can(Some(&["#0: Key"])), can(Some(&[])), true, Change::None),
            (can(None), can(Some(&[])), true, Change::None),
            // What a body needs, once written, asks nothing new.
            (bounds(&[], &["Send"]), bounds(&["Send"], &[]), true, Change::None),
            (bounds(&[], &[]), bounds(&[], &["Send"]), true, Change::Breaks),
            (bounds(&[], &[]), bounds(&[], &["Send"]), false, Change::None),
            (bounds(&["Key"], &[]), bounds(&[], &[]), false, Change::Breaks),
            (needs(&[]), needs(&["Bmi2"]), true, Change::Breaks),
            (needs(&["Bmi2"]), needs(&[]), true, Change::None),
        ] {
            assert_eq!(one(new.clone()).since(&one(old.clone()), whole), change, "{old:?} to {new:?}");
        }
        // What one side does not have at all.
        assert_eq!(one(Fact::Is("Int".into())).since(&Declared::default(), true), Change::Breaks);
        assert_eq!(Declared::default().since(&one(can(Some(&[]))), true), Change::Breaks);
        assert_eq!(Declared::default().since(&one(can(None)), true), Change::None);
        assert_eq!(one(can(Some(&[]))).since(&Declared::default(), true), Change::None);
    }
}
