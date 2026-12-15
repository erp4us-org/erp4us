//! `registry access ...`: the same operations as the HTTP API for the operator's command
//! line (`erpctl user` and `erpctl role` run it inside the Registry container).
//!
//! ```text
//! registry access users list   --tenant T --organization O
//! registry access users add    --tenant T --organization O --email E --first-name F --last-name L [--role ID]...
//! registry access users remove --tenant T --organization O --email E
//! registry access roles list   --tenant T --organization O
//! ```
//! The result is one JSON document on standard output; a refusal is a problem document on
//! standard error and exit status 1.
use super::{Access, NewUser, Refusal};
use erp4us_identity::Scope;
use serde_json::{Value, json};
use std::{collections::HashMap, io, sync::Arc};
use uuid::Uuid;

pub(crate) const USAGE: &str = "usage: registry access users list|add|remove | roles list \
--tenant UUID --organization UUID [--email E --first-name F --last-name L --role ID...]";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    ListUsers,
    AddUser(Vec<String>),
    RemoveUser,
    ListRoles,
}

#[derive(Debug)]
pub(crate) struct Invocation {
    pub(crate) command: Command,
    pub(crate) scope: Scope,
    options: HashMap<String, String>,
}

/// Parse the words after `registry access`.
pub(crate) fn parse(words: &[String]) -> Option<Invocation> {
    let (noun, verb, rest) = match words {
        [noun, verb, rest @ ..] => (noun.as_str(), verb.as_str(), rest),
        _ => return None,
    };
    let mut options = HashMap::new();
    let mut roles = Vec::new();
    let mut pairs = rest.chunks(2);
    for pair in pairs.by_ref() {
        let [name, value] = pair else { return None };
        let name = name.strip_prefix("--")?;
        if !matches!(
            name,
            "tenant" | "organization" | "email" | "first-name" | "last-name" | "role"
        ) {
            return None;
        }
        if name == "role" {
            roles.push(value.clone());
        } else if options.insert(name.to_owned(), value.clone()).is_some() {
            return None;
        }
    }
    let command = match (noun, verb) {
        ("users", "list") => Command::ListUsers,
        ("users", "add") => Command::AddUser(roles),
        ("users", "remove") => Command::RemoveUser,
        ("roles", "list") => Command::ListRoles,
        _ => return None,
    };
    let uuid = |name: &str| {
        options
            .get(name)
            .and_then(|value| Uuid::try_parse(value).ok())
    };
    let scope = Scope {
        tenant: uuid("tenant")?,
        organization: uuid("organization")?,
        // The operator at the host, not a person of the company.
        actor: Uuid::nil(),
    };
    let needs: &[&str] = match command {
        Command::AddUser(_) => &["email", "first-name", "last-name"],
        Command::RemoveUser => &["email"],
        Command::ListUsers | Command::ListRoles => &[],
    };
    needs
        .iter()
        .all(|name| options.contains_key(*name))
        .then_some(Invocation {
            command,
            scope,
            options,
        })
}

/// Run one command; the answer or the problem document, and whether it succeeded.
pub(crate) async fn run(access: &Arc<Access>, invocation: Invocation) -> (Value, bool) {
    let scope = invocation.scope;
    let option = |name: &str| invocation.options.get(name).cloned().unwrap_or_default();
    let outcome: Result<Value, Refusal> = async {
        match invocation.command {
            Command::ListUsers => Ok(json!({ "users": access.users(scope).await? })),
            Command::ListRoles => Ok(json!({ "roles": access.roles(scope).await? })),
            Command::AddUser(roles) => {
                access
                    .add_user(
                        scope,
                        NewUser {
                            first_name: option("first-name"),
                            last_name: option("last-name"),
                            email: option("email"),
                            roles,
                        },
                    )
                    .await
            }
            Command::RemoveUser => {
                let id = access.user_by_email(&option("email")).await?;
                access.remove_user(scope, id).await?;
                Ok(json!({ "removed": id }))
            }
        }
    }
    .await;
    match outcome {
        Ok(value) => (value, true),
        Err(refusal) => (
            json!({
                "status": refusal.status.as_u16(),
                "title": refusal.title,
                "detail": refusal.detail,
            }),
            false,
        ),
    }
}

/// Print the result: JSON on standard output, or the problem on standard error.
pub(crate) fn print(value: &Value, success: bool) -> io::Result<()> {
    use std::io::Write;
    let text = serde_json::to_string(value).map_err(io::Error::other)?;
    if success {
        writeln!(io::stdout().lock(), "{text}")
    } else {
        writeln!(io::stderr().lock(), "{text}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split(' ').map(str::to_owned).collect()
    }

    const SCOPE: &str = "--tenant 00000000-0000-0000-0000-000000000001 --organization 00000000-0000-0000-0000-000000000002";

    #[test]
    fn parses_the_documented_commands() {
        let add = parse(&words(&format!(
            "users add {SCOPE} --email max@example.com --first-name Max --last-name Muster --role purchasing --role sales"
        )))
        .unwrap();
        assert_eq!(
            add.command,
            Command::AddUser(vec!["purchasing".into(), "sales".into()])
        );
        assert_eq!(add.scope.tenant, Uuid::from_u128(1));
        assert_eq!(add.scope.organization, Uuid::from_u128(2));
        assert!(add.scope.actor.is_nil());
        assert_eq!(
            parse(&words(&format!("users list {SCOPE}")))
                .unwrap()
                .command,
            Command::ListUsers
        );
        assert_eq!(
            parse(&words(&format!("roles list {SCOPE}")))
                .unwrap()
                .command,
            Command::ListRoles
        );
        assert_eq!(
            parse(&words(&format!(
                "users remove {SCOPE} --email max@example.com"
            )))
            .unwrap()
            .command,
            Command::RemoveUser
        );
    }

    #[test]
    fn rejects_incomplete_or_unknown_input() {
        for text in [
            "users list".to_owned(),
            format!("users add {SCOPE} --email max@example.com"),
            format!("users remove {SCOPE}"),
            format!("users list {SCOPE} --password secret"),
            format!("users list {SCOPE} --tenant"),
            format!("roles add {SCOPE}"),
            format!("users list {SCOPE} --email a@b.de --email c@d.de"),
            "users list --tenant x --organization y".to_owned(),
        ] {
            assert!(parse(&words(&text)).is_none(), "{text}");
        }
    }
}
