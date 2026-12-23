//! The Stack: the open documents, without tabs. `recent` keeps them most recent first, for the
//! Stack list (⌘E) and ⌃Tab; the order of opening (the counter) is the order of `TasApp::entries`.

/// Most-recent order of the open documents, by path.
#[derive(Debug, Default)]
pub struct Stack {
    recent: Vec<String>,
    /// Position of a running ⌃Tab cycle; the order changes only when ⌃ is released.
    cycle: Option<usize>,
}

impl Stack {
    /// `path` is now the current document.
    pub fn visit(&mut self, path: &str) {
        self.remove(path);
        self.recent.insert(0, path.to_owned());
    }

    /// One ⌃Tab (or ⌃⇧Tab with `back`) step; the document to show.
    pub fn step(&mut self, back: bool) -> Option<&str> {
        let len = self.recent.len();
        if len < 2 {
            return None;
        }
        let at = self.cycle.unwrap_or(0);
        let next = (at + if back { len - 1 } else { 1 }) % len;
        self.cycle = Some(next);
        self.recent.get(next).map(String::as_str)
    }

    /// Ends a ⌃Tab cycle: the shown document becomes the most recent.
    pub fn commit(&mut self) {
        if let Some(at) = self.cycle.take()
            && at < self.recent.len()
        {
            let path = self.recent.remove(at);
            self.recent.insert(0, path);
        }
    }

    pub fn remove(&mut self, path: &str) {
        self.commit();
        self.recent.retain(|p| p != path);
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn recent(&self) -> &[String] {
        &self.recent
    }
}

/// "3 / 7": the place of the entry `active` (index in opening order) of `len`, newest first.
pub fn counter(active: usize, len: usize) -> String {
    format!("{} / {len}", len.saturating_sub(active))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack() -> Stack {
        let mut s = Stack::default();
        for p in ["a", "b", "c"] {
            s.visit(p);
        }
        s
    }

    #[test]
    fn most_recent_first() {
        let mut s = stack();
        assert_eq!(s.recent(), ["c", "b", "a"]);
        s.visit("a");
        assert_eq!(s.recent(), ["a", "c", "b"]);
        s.remove("c");
        assert_eq!(s.recent(), ["a", "b"]);
    }

    #[test]
    fn ctrl_tab_walks_and_commits_on_release() {
        let mut s = stack();
        assert_eq!(s.step(false), Some("b"));
        assert_eq!(s.step(false), Some("a"));
        assert_eq!(s.recent(), ["c", "b", "a"]);
        s.commit();
        assert_eq!(s.recent(), ["a", "c", "b"]);
        // One press and release toggles between the last two.
        assert_eq!(s.step(false), Some("c"));
        s.commit();
        assert_eq!(s.step(false), Some("a"));
        s.commit();
        assert_eq!(s.step(true), Some("b"));
    }

    #[test]
    fn nothing_to_cycle() {
        let mut s = Stack::default();
        assert_eq!(s.step(false), None);
        s.visit("a");
        assert_eq!(s.step(true), None);
        assert_eq!(counter(0, 7), "7 / 7");
        assert_eq!(counter(4, 7), "3 / 7");
    }
}
