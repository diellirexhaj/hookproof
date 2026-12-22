//! The `matcher` field.

#[derive(Debug, Clone)]
pub enum Matcher {
    All,
    Exact(Vec<String>),
    /// JavaScript syntax, not anchored.
    Pattern(Box<regress::Regex>),
    /// Never matches.
    Invalid(String),
}

impl Matcher {
    /// `narrow` is the smaller set of plain characters that `FileChanged` and
    /// `StopFailure` use.
    pub fn parse(text: Option<&str>, narrow: bool) -> Matcher {
        let text = match text {
            None | Some("" | "*") => return Matcher::All,
            Some(t) => t,
        };
        let plain = |c: char| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '|')
                || (!narrow && matches!(c, '-' | ' ' | ','))
        };
        if text.chars().all(plain) {
            let split = |c: char| c == '|' || (!narrow && c == ',');
            return Matcher::Exact(text.split(split).map(|s| s.trim().to_owned()).collect());
        }
        match regress::Regex::new(text) {
            Ok(r) => Matcher::Pattern(Box::new(r)),
            Err(e) => Matcher::Invalid(e.to_string()),
        }
    }

    pub fn matches(&self, value: &str) -> bool {
        match self {
            Matcher::All => true,
            Matcher::Exact(names) => names.iter().any(|n| n == value),
            Matcher::Pattern(r) => r.find(value).is_some(),
            Matcher::Invalid(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(matcher: &str, value: &str) -> bool {
        Matcher::parse(Some(matcher), false).matches(value)
    }

    #[test]
    fn follows_the_documented_examples() {
        for all in [None, Some(""), Some("*")] {
            assert!(Matcher::parse(all, false).matches("Anything"));
        }
        assert!(hit("Edit|Write", "Write") && hit("Edit, Write", "Write"));
        assert!(!hit("Edit|Write", "NotebookEdit"));
        // A regular expression is not anchored.
        assert!(hit("Edit.*", "NotebookEdit") && !hit("^Edit$", "NotebookEdit"));
        assert!(!hit("bash", "Bash"));
        assert!(!hit("mcp__memory", "mcp__memory__create"));
        assert!(!hit("mcp__brave-search", "mcp__brave-search__web"));
        assert!(hit("mcp__memory__.*", "mcp__memory__create"));
    }

    #[test]
    fn narrow_events_read_a_comma_as_a_pattern() {
        assert!(!Matcher::parse(Some("a,b"), true).matches("a"));
        assert!(Matcher::parse(Some("a|b"), true).matches("b"));
        // The dots make this a pattern, which happens to match.
        assert!(Matcher::parse(Some(".envrc|.env"), true).matches(".env"));
    }

    #[test]
    fn a_glob_is_not_a_pattern() {
        assert!(matches!(
            Matcher::parse(Some("*.py"), false),
            Matcher::Invalid(_)
        ));
    }
}
