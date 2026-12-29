//! A program that completes its own command line in bash. After `complete -C <program> <program>`, Tab
//! starts the program with the line in `COMP_LINE` and `COMP_POINT` and with its name, the part of the
//! word that will be replaced and the word before it as arguments.

use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Typed {
    /// The words between the program and the word at the cursor.
    pub before: Vec<String>,
    /// The word at the cursor, as far as it is typed.
    pub word: String,
    /// The end of `word` that bash replaces: it also breaks words at `=` and `:`.
    replaced: String,
}

impl Typed {
    /// What was typed, from the arguments after the program's name; `None` when bash did not start the
    /// program for a completion.
    pub fn from_env(args: &[String]) -> Option<Self> {
        let [name, replaced, _] = args else {
            return None;
        };
        let line = std::env::var("COMP_LINE").ok()?;
        let point = std::env::var("COMP_POINT").ok()?.parse().ok()?;
        Some(Self::read(&line, point, name, replaced))
    }

    pub fn read(line: &str, point: usize, name: &str, replaced: &str) -> Self {
        let mut words = vec![String::new()];
        let mut escaped = false;
        for c in line.get(..point).unwrap_or(line).chars() {
            if c.is_whitespace() && !escaped {
                if words.last().is_some_and(|word| !word.is_empty()) {
                    words.push(String::new());
                }
            } else if let Some(word) = words.last_mut() {
                word.push(c);
            }
            escaped = c == '\\' && !escaped;
        }
        let word = words.pop().unwrap_or_default();
        let file = |word: &str| Path::new(word).file_name().map(ToOwned::to_owned);
        // The program may stand after another one, such as sudo.
        let program = words.iter().position(|word| file(word) == file(name));
        Self {
            before: words.split_off(program.map_or(0, |at| at + 1)),
            word,
            replaced: replaced.to_owned(),
        }
    }

    /// The answer bash reads: of the `offers` for the whole word, those that begin with what is typed,
    /// a line each. An offer that ends the word ends with a space.
    pub fn answer(&self, offers: impl IntoIterator<Item = String>) -> String {
        let kept = self.word.strip_suffix(&self.replaced).map_or(0, str::len);
        offers
            .into_iter()
            .filter(|offer| offer.starts_with(&self.word))
            .map(|offer| format!("{}\n", &offer[kept..]))
            .collect()
    }
}

/// A value as it is typed in a shell.
pub fn shell_word(value: &str) -> String {
    let mut word = String::with_capacity(value.len());
    for c in value.chars() {
        if !c.is_alphanumeric() && !"-_./@:,+%=~".contains(c) {
            word.push('\\');
        }
        word.push(c);
    }
    word
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(line: &str, replaced: &str) -> Typed {
        Typed::read(line, line.len(), "xwhmapi", replaced)
    }

    #[test]
    fn the_words_before_the_cursor_belong_to_the_program() {
        let at = typed("sudo /usr/local/bin/xwhmapi  account sus", "sus");
        assert_eq!(at.before, ["account"]);
        assert_eq!(at.word, "sus");
        assert!(typed("xwhmapi ", "").before.is_empty());
        let middle = Typed::read("xwhmapi acc list", 11, "xwhmapi", "acc");
        assert_eq!((middle.before.len(), middle.word.as_str()), (0, "acc"));
    }

    #[test]
    fn the_answer_replaces_only_what_bash_does() {
        let offers = || ["plan=Big\\ one ", "plan=Small "].map(str::to_owned);
        assert_eq!(typed("xwhmapi x plan=S", "S").answer(offers()), "Small \n");
        assert_eq!(
            typed("xwhmapi x plan=", "").answer(offers()),
            "Big\\ one \nSmall \n"
        );
        // Where COMP_WORDBREAKS has no `=`.
        assert_eq!(
            typed("xwhmapi x plan=S", "plan=S").answer(offers()),
            "plan=Small \n"
        );
        let spaced = typed("xwhmapi x plan=Big\\ o", "Big\\ o");
        assert_eq!(spaced.answer(offers()), "Big\\ one \n");
        assert_eq!(shell_word("Big one's"), "Big\\ one\\'s");
    }
}
