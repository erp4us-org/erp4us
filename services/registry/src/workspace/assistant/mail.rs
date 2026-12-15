//! "Send quotation SQ-12 to the customer" (#712): the assistant prepares the mail and a person
//! confirms before Documents sends it. The recipient is the mail address in the customer's
//! contact, the subject and text come from a short template in the customer's language, and
//! the issued quotation's PDF is attached by reference; Documents reads it from Sales with the
//! confirming person's own credentials and stores the sent mail with the quotation.
use super::{
    actions::{Kind, Prepared, Shape},
    process::{Language, Run, text},
    tools::{Outcome, Tool},
};
use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;

pub(super) const SHAPES: &[Shape] = &[
    ("send quotation ", " to the customer", Language::English),
    ("mail quotation ", " to the customer", Language::English),
    ("email quotation ", " to the customer", Language::English),
    ("e-mail quotation ", " to the customer", Language::English),
    ("sende angebot ", " an den kunden", Language::German),
    ("schicke angebot ", " an den kunden", Language::German),
    ("angebot ", " an den kunden senden", Language::German),
    ("angebot ", " an den kunden schicken", Language::German),
];

/// The first plain mail address in a free-text contact such as "Erika Muster, einkauf@kunde.de".
fn mail_address(contact: &str) -> Option<String> {
    contact
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '<' | '>' | '(' | ')'))
        .map(|word| word.trim_matches(|c: char| matches!(c, '.' | ':' | '"' | '\'')))
        .find(|word| {
            let Some((local, domain)) = word.split_once('@') else {
                return false;
            };
            !local.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
                && word.len() <= 254
                && word
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"@.-_+".contains(&b))
        })
        .map(str::to_owned)
}

fn template(language: &str, number: &str, name: &str) -> (String, String) {
    if language == "de" {
        (
            format!("Angebot {number}"),
            format!(
                "Guten Tag,\n\nanbei erhalten Sie unser Angebot {number} für {name}.\n\nBei Fragen melden Sie sich gerne.\n\nMit freundlichen Grüßen\n"
            ),
        )
    } else {
        (
            format!("Quotation {number}"),
            format!(
                "Hello,\n\nplease find attached our quotation {number} for {name}.\n\nDo not hesitate to contact us with any questions.\n\nKind regards\n"
            ),
        )
    }
}

pub(super) async fn prepare(run: &mut Run<'_>, number: &str) -> Result<(), StatusCode> {
    let (outcome, page) = run
        .read(Tool::QuotationByNumber, json!({"quotation_number": number}))
        .await?;
    match outcome {
        Outcome::Found => {}
        Outcome::Forbidden => {
            run.refused("Sales");
            return Ok(());
        }
        _ => {
            run.say(
                format!("There is no quotation {number} that you may see."),
                format!("Es gibt kein Angebot {number}, das Sie sehen dürfen."),
            );
            return Ok(());
        }
    }
    let quotation = &page["items"][0];
    let id = quotation["id"]
        .as_str()
        .and_then(|id| Uuid::try_parse(id).ok())
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let status = text(&quotation["status"]).unwrap_or("?");
    if status == "draft" {
        run.say(
            format!("Quotation {number} is still a draft; issue it before sending it."),
            format!("Angebot {number} ist noch ein Entwurf; bitte zuerst ausstellen."),
        );
        return Ok(());
    }
    let customer = &quotation["offer"]["customer"];
    let customer_id = customer["id"]
        .as_str()
        .and_then(|id| Uuid::try_parse(id).ok())
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let (outcome, partner) = run
        .read(Tool::PartnerGet, json!({"partner_id": customer_id}))
        .await?;
    if outcome == Outcome::Forbidden {
        run.refused("Master Data");
        return Ok(());
    }
    let name = text(&partner["name"])
        .or_else(|| text(&customer["name"]))
        .unwrap_or("?")
        .to_owned();
    let code = text(&partner["code"])
        .or_else(|| text(&customer["code"]))
        .unwrap_or("?")
        .to_owned();
    let Some(to) = text(&partner["profile"]["contact"]).and_then(mail_address) else {
        run.say(
            format!(
                "{name} ({code}) has no mail address in its contact. Add one to the partner, then ask again."
            ),
            format!(
                "{name} ({code}) hat keine E-Mail-Adresse im Kontakt. Bitte beim Partner ergänzen und erneut fragen."
            ),
        );
        return Ok(());
    };
    let language = text(&partner["profile"]["language"]).unwrap_or(match run.language {
        Language::German => "de",
        _ => "en",
    });
    let (subject, body) = template(language, number, &name);
    run.say(
        format!(
            "Send quotation {number} to {name} ({code}) at {to}: subject \"{subject}\", with the quotation PDF attached. The mail goes out from the company mailbox and is stored with the quotation."
        ),
        format!(
            "Angebot {number} an {name} ({code}) senden, an {to}: Betreff „{subject}“, mit dem Angebots-PDF im Anhang. Die Mail geht aus dem Firmenpostfach und wird beim Angebot abgelegt."
        ),
    );
    let reference = json!({"kind": "sales-quotation", "id": id});
    run.prepared = Some(Prepared {
        kind: Kind::QuotationMail,
        path: "/v1/documents/mail/outbound".into(),
        body: json!({
            "command_id": Uuid::new_v4(),
            "to": [to],
            "subject": subject,
            "text": body,
            "attachments": [reference],
            "about": reference,
        }),
        summary: String::new(),
        details: json!({
            "quotation": {"id": id, "quotation_number": number, "status": status},
            "customer": {"id": customer_id, "code": code, "name": name},
            "to": to,
            "subject": subject,
            "text": body,
        }),
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_mail_address_in_a_free_text_contact() {
        assert_eq!(
            mail_address("Erika Muster, Einkauf <einkauf@kunde.example>").as_deref(),
            Some("einkauf@kunde.example")
        );
        assert_eq!(
            mail_address("Tel. 0711 123; mail: e.muster@kunde.example.").as_deref(),
            Some("e.muster@kunde.example")
        );
        assert_eq!(mail_address("Erika Muster, Tel. 0711 123"), None);
        assert_eq!(mail_address("@kunde.example x@localhost"), None);
    }

    #[test]
    fn the_template_follows_the_customer_language() {
        let (subject, text) = template("de", "SQ-00000012", "Müller GmbH");
        assert_eq!(subject, "Angebot SQ-00000012");
        assert!(text.contains("unser Angebot SQ-00000012 für Müller GmbH"));
        assert_eq!(
            template("en", "SQ-00000012", "Acme").0,
            "Quotation SQ-00000012"
        );
    }
}
