use regex::Regex;
use rustty_vt::pane_metadata::{Context, PaneMetadata};
use std::borrow::Cow;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutlinerMetadataIcons(Vec<(Key, Vec<Rule>)>);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Key {
    Variable(String),
    Context(String),
    EndedContext(String),
    Program(String),
}

#[derive(Clone, Debug, PartialEq)]
struct Rule {
    matcher: Matcher,
    icon: String,
}

#[derive(Clone, Debug)]
enum Matcher {
    Exact(String),
    Regex(Regex),
}

impl PartialEq for Matcher {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Exact(a), Self::Exact(b)) => a == b,
            (Self::Regex(a), Self::Regex(b)) => a.as_str() == b.as_str(),
            _ => false,
        }
    }
}

impl OutlinerMetadataIcons {
    pub(super) fn apply(&mut self, value: &str) -> Result<(), &'static str> {
        if value.is_empty() {
            self.0.clear();
            return Ok(());
        }
        let (key, rest) = value
            .split_once('=')
            .ok_or("expected key = value => icon")?;
        let (pattern, icon) = rest
            .rsplit_once("=>")
            .ok_or("expected key = value => icon")?;
        let key = Key::parse(key.trim())?;
        let icon = icon.trim();
        if icon.is_empty()
            || icon
                .chars()
                .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
        {
            return Err("metadata icon must contain nonempty, single-line text");
        }
        let pattern = pattern.trim();
        let regex = pattern.strip_prefix("regex:");
        let pattern = regex
            .or_else(|| pattern.strip_prefix("exact:"))
            .unwrap_or(pattern)
            .trim();
        if pattern.starts_with('"') && (pattern.len() == 1 || !pattern.ends_with('"')) {
            return Err("unmatched quote in metadata icon pattern");
        }
        let pattern = super::unquote(pattern);
        let matcher = if regex.is_some() {
            Matcher::Regex(Regex::new(pattern).map_err(|_| "invalid metadata icon regex")?)
        } else {
            Matcher::Exact(pattern.to_owned())
        };
        let rule = Rule {
            matcher,
            icon: icon.to_owned(),
        };
        match self.0.iter_mut().find(|(existing, _)| existing == &key) {
            Some((_, rules)) => rules.push(rule),
            None => self.0.push((key, vec![rule])),
        }
        Ok(())
    }

    /// The first matching rule for each key, in order of the keys' first declaration.
    pub fn matching<'a>(&'a self, metadata: &'a PaneMetadata) -> impl Iterator<Item = &'a str> {
        self.0.iter().filter_map(|(key, rules)| {
            let value = key.value(metadata)?;
            rules.iter().find_map(|rule| {
                let matched = match &rule.matcher {
                    Matcher::Exact(pattern) => pattern == value.as_ref(),
                    Matcher::Regex(regex) => regex.is_match(&value),
                };
                matched.then_some(rule.icon.as_str())
            })
        })
    }
}

impl Key {
    fn parse(key: &str) -> Result<Self, &'static str> {
        const ERROR: &str =
            "expected a metadata key or a 1337., 3008., 3008.end. or 7501. qualified key";
        let (namespace, name) = key.rsplit_once('.').unwrap_or(("1337", key));
        if name.is_empty() || name.contains([';', '=']) || name.chars().any(char::is_control) {
            return Err(ERROR);
        }
        let name = name.to_owned();
        match namespace {
            "1337" => Ok(Self::Variable(name)),
            "3008" => Ok(Self::Context(name)),
            "3008.end" => Ok(Self::EndedContext(name)),
            "7501" => Ok(Self::Program(name)),
            _ => Err(ERROR),
        }
    }

    fn value<'a>(&self, metadata: &'a PaneMetadata) -> Option<Cow<'a, str>> {
        fn field<'a>(context: &'a Context, key: &str) -> Option<&'a str> {
            if key == "id" {
                Some(&context.id)
            } else {
                context.fields.get(key).map(String::as_str)
            }
        }

        let value = match self {
            Self::Variable(key) => metadata.user_vars().get(key).map(String::as_str),
            Self::Context(key) => metadata
                .contexts()
                .iter()
                .rev()
                .find_map(|context| field(context, key)),
            Self::EndedContext(key) => field(metadata.last_ended_context()?, key),
            Self::Program(key) => {
                let records = metadata.program_status();
                let report = records.most_urgent()?;
                match key.as_str() {
                    "id" => report.id.as_deref(),
                    "state" => Some(report.state.as_str()),
                    "kind" => report.kind.map(|kind| kind.as_str()),
                    "progress" => {
                        return report
                            .progress
                            .map(|progress| Cow::Owned(progress.to_string()));
                    }
                    "app" => Some(records.app_for(report)).filter(|app| !app.is_empty()),
                    "title" => Some(report.title.as_str()).filter(|title| !title.is_empty()),
                    "msg" => Some(report.message.as_str()).filter(|message| !message.is_empty()),
                    _ => None,
                }
            }
        };
        value.map(Cow::Borrowed)
    }
}
