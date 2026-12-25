//! Interned element ids. An [`Id`] is a copy of a pointer to its name: equal names are one allocation, so
//! comparing, hashing and copying an id never touches the string, and a frame that names elements it named
//! before allocates nothing. Names live for the program (they are leaked once, on first use), so a UI
//! that makes unbounded new names (a counter in an id) grows by each new one.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, PoisonError, RwLock};

/// An element's name, interned. `Id::default()` is the empty (unnamed) id.
#[derive(Clone, Copy)]
pub struct Id(&'static str);

static NAMES: LazyLock<RwLock<HashSet<&'static str>>> = LazyLock::new(RwLock::default);

/// Hashes words in one folded multiply: the join cache's keys are addresses.
#[derive(Default)]
struct WordHasher(u64);
impl std::hash::Hasher for WordHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }
    #[inline]
    fn write_u64(&mut self, x: u64) {
        let m = u128::from(self.0 ^ x) * 0x9e37_79b9_7f4a_7c15;
        self.0 = (m as u64) ^ ((m >> 64) as u64);
    }
    #[inline]
    fn write_usize(&mut self, x: usize) {
        self.write_u64(x as u64);
    }
}
type Joined = HashMap<(usize, usize), Id, std::hash::BuildHasherDefault<WordHasher>>;
thread_local! {
    /// `(id, tag)` by address to the interned `"{id}::{tag}"`; per thread, so a hit takes no lock.
    static JOINED: std::cell::RefCell<Joined> = std::cell::RefCell::default();
}
static EMPTY: &str = "";

fn intern(s: &str) -> &'static str {
    if s.is_empty() {
        return EMPTY;
    }
    if let Some(&k) = NAMES.read().unwrap_or_else(PoisonError::into_inner).get(s) {
        return k;
    }
    let mut names = NAMES.write().unwrap_or_else(PoisonError::into_inner);
    if let Some(&k) = names.get(s) {
        return k;
    }
    let k: &'static str = Box::leak(s.into());
    names.insert(k);
    k
}

impl Id {
    /// The interned id named `s`.
    #[inline]
    #[must_use]
    pub fn of(s: &str) -> Self {
        Self(intern(s))
    }
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }
    #[inline]
    #[must_use]
    pub const fn is_named(self) -> bool {
        !self.0.is_empty()
    }
    /// The id `"{self}::{tag}"`: a part's name derived from its owner's. Allocation-free after the first call
    /// for a pair.
    #[must_use]
    pub fn join(self, tag: &'static str) -> Self {
        let key = (
            self.0.as_ptr() as usize,
            tag.as_ptr() as usize ^ (tag.len() << 48),
        );
        if let Some(id) = JOINED.with(|j| j.borrow().get(&key).copied()) {
            return id;
        }
        let id = Self(intern(&format!("{}::{tag}", self.0)));
        JOINED.with(|j| j.borrow_mut().insert(key, id));
        id
    }
}

impl Default for Id {
    #[inline]
    fn default() -> Self {
        Self(EMPTY)
    }
}
impl PartialEq for Id {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}
impl Eq for Id {}
impl std::hash::Hash for Id {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        h.write_usize(self.0.as_ptr() as usize);
    }
}
impl PartialOrd for Id {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Id {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(other.0)
    }
}
impl std::fmt::Debug for Id {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.0, f)
    }
}
impl std::fmt::Display for Id {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::ops::Deref for Id {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        self.0
    }
}
impl AsRef<str> for Id {
    #[inline]
    fn as_ref(&self) -> &str {
        self.0
    }
}
impl PartialEq<str> for Id {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}
impl PartialEq<&str> for Id {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}
impl PartialEq<String> for Id {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.0 == other
    }
}
impl PartialEq<Id> for &str {
    #[inline]
    fn eq(&self, other: &Id) -> bool {
        *self == other.0
    }
}
impl From<&str> for Id {
    #[inline]
    fn from(s: &str) -> Self {
        Self::of(s)
    }
}
impl From<String> for Id {
    #[inline]
    fn from(s: String) -> Self {
        Self::of(&s)
    }
}
impl From<&String> for Id {
    #[inline]
    fn from(s: &String) -> Self {
        Self::of(s)
    }
}
impl From<&Id> for Id {
    #[inline]
    fn from(id: &Self) -> Self {
        *id
    }
}
impl From<Id> for String {
    #[inline]
    fn from(id: Id) -> Self {
        id.0.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Oracle: string equality. Ids are equal exactly when their names are, however each was made (a fresh
    /// `String`, a slice of a longer one, a join), and `join` names `"{a}::{b}"`.
    #[test]
    fn ids_are_equal_exactly_when_their_names_are() {
        let long = String::from("knob::hover-and-more");
        let names = ["knob", "knob::hover", "slider", "", "knob ", "Knob"];
        let made: Vec<Id> = names.iter().map(|n| Id::from(n.to_string())).collect();
        for (i, a) in names.iter().enumerate() {
            for (j, b) in names.iter().enumerate() {
                assert_eq!(made[i] == made[j], a == b, "{a:?} vs {b:?}");
                assert_eq!(made[i].cmp(&made[j]), a.cmp(b), "{a:?} vs {b:?}");
            }
            assert_eq!(made[i].as_str(), *a);
            assert_eq!(made[i].is_named(), !a.is_empty());
        }
        assert_eq!(
            Id::of(&long[..11]),
            made[1],
            "a slice interns to the same id"
        );
        assert_eq!(Id::default(), made[3], "the default is the empty id");
        for tag in ["hover", "thumb"] {
            let j = made[0].join(tag);
            assert_eq!(j.as_str(), format!("knob::{tag}"));
            assert_eq!(j, made[0].join(tag), "a second join is the same id");
        }
        assert_eq!(
            made[0].join("hover"),
            made[1],
            "a join is the id of its name"
        );
        assert_ne!(
            made[2].join("hover"),
            made[1],
            "the owner is part of a join"
        );
    }
}
