//! `@type[N]` counts every section of a type in file order, named ones
//! included. `diff` and the deploy up-to-date check derive it here to compare
//! against `uci show`.

use std::collections::HashMap;

/// Assigns `@type[N]` indices; call `place_*` once per section, in the order it
/// is written to the file.
#[derive(Default)]
pub(crate) struct SectionIndex<'a> {
    next: HashMap<&'a str, usize>,
}

impl<'a> SectionIndex<'a> {
    pub(crate) fn new() -> Self {
        Self {
            next: HashMap::new(),
        }
    }

    /// A named section occupies a slot but is addressed by name.
    pub(crate) fn place_named(&mut self, ty: &'a str) {
        *self.next.entry(ty).or_insert(0) += 1;
    }

    pub(crate) fn place_anonymous(&mut self, ty: &'a str) -> usize {
        let idx = self.next.entry(ty).or_insert(0);
        let placed = *idx;
        *idx += 1;
        placed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_sections_shift_anonymous_indices() {
        let mut index = SectionIndex::new();
        index.place_named("zone");
        assert_eq!(index.place_anonymous("zone"), 1);
        index.place_named("zone");
        assert_eq!(index.place_anonymous("zone"), 3);
    }

    #[test]
    fn types_count_independently() {
        let mut index = SectionIndex::new();
        index.place_named("zone");
        assert_eq!(index.place_anonymous("rule"), 0);
        assert_eq!(index.place_anonymous("zone"), 1);
        assert_eq!(index.place_anonymous("rule"), 1);
    }
}
