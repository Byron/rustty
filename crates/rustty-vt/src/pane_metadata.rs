//! Pane metadata from OSC 3008 and OSC 1337 alongside OSC 7501 records.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

impl crate::Terminal {
    pub fn pane_metadata(&self) -> Arc<PaneMetadata> {
        self.pane_metadata.clone()
    }
}

const MAX_CONTEXT_DEPTH: usize = 32;
const MAX_CONTEXT_BODY: usize = 16 * 1024;
const MAX_USER_VARS: usize = 64;
const MAX_USER_VAR_BODY: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    pub id: String,
    pub fields: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Details {
    contexts: Vec<Context>,
    last_ended: Option<Context>,
    user_vars: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneMetadata {
    pub(crate) details: Details,
    pub(crate) program_status: crate::program_status::Records,
}

impl PaneMetadata {
    pub fn is_empty(&self) -> bool {
        self.details.is_empty() && self.program_status.is_empty()
    }

    pub fn contexts(&self) -> &[Context] {
        &self.details.contexts
    }

    pub fn last_ended_context(&self) -> Option<&Context> {
        self.details.last_ended.as_ref()
    }

    pub fn user_vars(&self) -> &BTreeMap<String, String> {
        &self.details.user_vars
    }

    pub fn program_status(&self) -> &crate::program_status::Records {
        &self.program_status
    }

    pub(crate) fn report_context(metadata: &mut Arc<Self>, body: &[u8]) {
        if body.len() > MAX_CONTEXT_BODY {
            return;
        }
        let mut parts = body.split(|&b| b == b';');
        let Some((action, id)) = parts
            .next()
            .and_then(|first| std::str::from_utf8(first).ok())
            .and_then(|first| first.split_once('='))
        else {
            return;
        };
        let end = match action {
            "start" => false,
            "end" => true,
            _ => return,
        };
        let id = unescape(id);
        if !valid_id(&id) {
            return;
        }
        let contexts = metadata.contexts();
        let index = contexts.iter().position(|context| context.id == id);
        if index.is_none() && (end || contexts.len() == MAX_CONTEXT_DEPTH) {
            return;
        }
        let index = index.unwrap_or(contexts.len());
        let fields = parts
            .filter_map(|part| {
                let (key, raw) = std::str::from_utf8(part).ok()?.split_once('=')?;
                let value = unescape(raw);
                valid_field(end, key, &value).then(|| (key.to_owned(), value))
            })
            .collect();
        let context = Context { id, fields };
        if end {
            let details = &mut Arc::make_mut(metadata).details;
            details.contexts.truncate(index);
            details.last_ended = Some(context);
        } else if contexts.last() != Some(&context) {
            let contexts = &mut Arc::make_mut(metadata).details.contexts;
            contexts.truncate(index);
            contexts.push(context);
        }
    }

    pub(crate) fn set_user_var(metadata: &mut Arc<Self>, assignment: &[u8]) {
        // The body includes the SetUserVar= command name.
        if assignment.len() + b"SetUserVar=".len() >= MAX_USER_VAR_BODY {
            return;
        }
        let Ok(assignment) = std::str::from_utf8(assignment) else {
            return;
        };
        let (name, encoded) = assignment
            .split_once('=')
            .map_or((assignment, None), |(name, encoded)| (name, Some(encoded)));
        if !valid_var_name(name) {
            return;
        }
        let vars = metadata.user_vars();
        let previous = vars.get(name);
        if let Some(encoded) = encoded {
            if previous.is_none() && vars.len() == MAX_USER_VARS {
                return;
            }
            let Some(value) = STANDARD
                .decode(encoded)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
            else {
                return;
            };
            if previous != Some(&value) {
                Arc::make_mut(metadata)
                    .details
                    .user_vars
                    .insert(name.to_owned(), value);
            }
        } else if previous.is_some() {
            Arc::make_mut(metadata).details.user_vars.remove(name);
        }
    }
}

impl Details {
    pub(crate) fn is_empty(&self) -> bool {
        self.contexts.is_empty() && self.last_ended.is_none() && self.user_vars.is_empty()
    }

    pub(crate) fn validate(&self) -> bool {
        self.contexts.len() <= MAX_CONTEXT_DEPTH
            && self.contexts.iter().enumerate().all(|(index, context)| {
                context.valid(false)
                    && !self.contexts[..index]
                        .iter()
                        .any(|other| other.id == context.id)
            })
            && self
                .last_ended
                .as_ref()
                .is_none_or(|context| context.valid(true))
            && self.user_vars.len() <= MAX_USER_VARS
            && self.user_vars.iter().all(|(name, value)| {
                valid_var_name(name)
                    && b"SetUserVar=".len() + name.len() + 1 + value.len().div_ceil(3) * 4
                        < MAX_USER_VAR_BODY
            })
    }
}

impl Context {
    fn valid(&self, end: bool) -> bool {
        valid_id(&self.id)
            && self
                .fields
                .iter()
                .all(|(key, value)| valid_field(end, key, value))
    }
}

fn unescape(raw: &str) -> String {
    raw.replace(r"\x3b", ";").replace(r"\x5c", "\\")
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| (b' '..=b'~').contains(&b))
}

fn valid_var_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['.', ';', '=']) && !name.chars().any(char::is_control)
}

fn valid_field(end: bool, key: &str, value: &str) -> bool {
    if value.len() > 255 || value.chars().any(char::is_control) {
        return false;
    }
    match (end, key) {
        (true, "exit") => matches!(value, "success" | "failure" | "crash" | "interrupt"),
        (true, "signal") => {
            value.starts_with("SIG")
                && value.len() > 3
                && value.bytes().all(|b| {
                    b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'+' | b'-')
                })
        }
        (false, "pid" | "pidfdid") | (true, "status") => {
            value.bytes().all(|b| b.is_ascii_digit()) && value.parse::<u64>().is_ok()
        }
        (false, "type") => matches!(
            value,
            "boot"
                | "container"
                | "vm"
                | "elevate"
                | "chpriv"
                | "subcontext"
                | "remote"
                | "shell"
                | "command"
                | "app"
                | "service"
                | "session"
        ),
        (false, "machineid" | "bootid") => {
            (32..=36).contains(&value.len())
                && value.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        }
        (false, "cmdline") => true,
        (
            false,
            "user" | "hostname" | "comm" | "cwd" | "vm" | "container" | "targetuser" | "targethost"
            | "sessionid",
        ) => !value.is_empty(),
        _ => false,
    }
}
