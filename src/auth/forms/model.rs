use super::*;

pub(super) const KINDS: &[&str] = &[
    "text",
    "email",
    "phone",
    "number",
    "textarea",
    "select",
    "radio",
    "checkboxes",
    "date",
    "hidden",
    "consent",
    "heading",
    "paragraph",
];

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Choice {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Field {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub label: String,
    pub placeholder: String,
    pub help: String,
    pub required: bool,
    pub default_value: String,
    pub width: u16,
    pub min_length: usize,
    pub max_length: usize,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub min_date: String,
    pub max_date: String,
    pub rule: String,
    pub options: Vec<Choice>,
}

impl Default for Field {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: "text".into(),
            name: String::new(),
            label: String::new(),
            placeholder: String::new(),
            help: String::new(),
            required: false,
            default_value: String::new(),
            width: 100,
            min_length: 0,
            max_length: 500,
            min: None,
            max: None,
            min_date: String::new(),
            max_date: String::new(),
            rule: "any".into(),
            options: Vec::new(),
        }
    }
}

impl Field {
    pub fn decorative(&self) -> bool {
        matches!(self.kind.as_str(), "heading" | "paragraph")
    }
    pub fn choice(&self) -> bool {
        matches!(self.kind.as_str(), "select" | "radio" | "checkboxes")
    }
    pub fn input_name(&self) -> String {
        format!("field_{}", self.id)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct FormSettings {
    pub submit_text: String,
    pub success_message: String,
    pub error_message: String,
    pub redirect: String,
    pub store: bool,
    pub spam: bool,
    pub recaptcha: bool,
    pub notify: bool,
    pub recipient: String,
    pub subject: String,
    pub sender_name: String,
    pub reply_to: String,
    pub email_body: String,
    pub confirmation: bool,
    pub confirmation_field: String,
    pub confirmation_subject: String,
    pub confirmation_body: String,
}

impl Default for FormSettings {
    fn default() -> Self {
        Self {
            submit_text: "Send message".into(),
            success_message: "Thank you. Your submission has been received.".into(),
            error_message: "Please check the highlighted fields and try again.".into(),
            redirect: String::new(),
            store: true,
            spam: true,
            recaptcha: false,
            notify: false,
            recipient: String::new(),
            subject: "New submission: {{form.name}}".into(),
            sender_name: "Ord Forms".into(),
            reply_to: String::new(),
            email_body: "{{all_fields}}\n\nSubmission: {{submission.id}}".into(),
            confirmation: false,
            confirmation_field: String::new(),
            confirmation_subject: "Thank you for contacting {{form.name}}".into(),
            confirmation_body: "We received your submission.".into(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct FormDefinition {
    pub id: u64,
    pub revision: u64,
    pub name: String,
    pub status: String,
    pub settings: FormSettings,
    #[serde(skip)]
    pub site_key: Option<String>,
    pub fields: Vec<Field>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Answer {
    pub id: String,
    pub name: String,
    pub label: String,
    pub kind: String,
    pub value: Vec<String>,
    pub display: Vec<String>,
}

fn single_line(value: &str, max: usize) -> bool {
    value.chars().count() <= max && !value.chars().any(char::is_control)
}

fn plain(value: &str, max: usize) -> bool {
    value.chars().count() <= max
        && !value
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

pub(super) fn valid_date(value: &str) -> bool {
    value.len() == 10
        && chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .is_ok_and(|date| date.format("%Y-%m-%d").to_string() == value)
}

pub(super) fn valid_redirect(value: &str) -> bool {
    value.is_empty()
        || (value.starts_with('/')
            && !value.starts_with("//")
            && value.len() <= 2048
            && !value.chars().any(|c| c.is_control() || c == '\\'))
}

fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 60
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

impl FormDefinition {
    /// `mail_ready` reports whether a mail transport resolves for the workspace;
    /// pass `true` in tests or when transport checks should be skipped.
    pub fn validate(&self, mail_ready: bool) -> Result<(), String> {
        let err = |s: &str| Err(s.to_owned());
        if self.name.trim().is_empty() || !single_line(&self.name, 120) {
            return err("Enter a form name of up to 120 characters.");
        }
        if !matches!(self.status.as_str(), "draft" | "published") {
            return err("Choose Draft or Published.");
        }
        if self.fields.len() > MAX_FIELDS {
            return err("A form can have at most 64 fields.");
        }
        let s = &self.settings;
        if s.submit_text.trim().is_empty()
            || !single_line(&s.submit_text, 120)
            || s.success_message.trim().is_empty()
            || !plain(&s.success_message, 2000)
            || s.error_message.trim().is_empty()
            || !plain(&s.error_message, 2000)
            || !valid_redirect(&s.redirect)
        {
            return err(
                "Check button text, messages, and redirect URL (use a local path such as /thank-you/).",
            );
        }
        if !s.store && !s.notify {
            return err(
                "Enable submission storage or an administrator notification to avoid losing submissions.",
            );
        }
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        for field in &self.fields {
            if field.id.len() != 32
                || !field
                    .id
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                || !ids.insert(&field.id)
                || !valid_name(&field.name)
                || !names.insert(&field.name)
                || !KINDS.contains(&field.kind.as_str())
                || field.label.trim().is_empty()
                || !plain(&field.label, 500)
                || !single_line(&field.placeholder, 500)
                || !plain(&field.help, 2000)
                || !plain(&field.default_value, 10_000)
                || !matches!(field.width, 25 | 50 | 100)
                || field.max_length == 0
                || field.max_length > 10_000
                || field.min_length > field.max_length
                || field.min.is_some_and(|n| !n.is_finite())
                || field.max.is_some_and(|n| !n.is_finite())
                || field.min.zip(field.max).is_some_and(|(a, b)| a > b)
                || !matches!(
                    field.rule.as_str(),
                    "any" | "letters" | "alphanumeric" | "digits"
                )
                || (!field.min_date.is_empty() && !valid_date(&field.min_date))
                || (!field.max_date.is_empty() && !valid_date(&field.max_date))
                || (!field.min_date.is_empty()
                    && !field.max_date.is_empty()
                    && field.min_date > field.max_date)
            {
                return Err(format!(
                    "Check configuration for '{}'. Field names and stable IDs must be unique.",
                    field.label
                ));
            }
            if field.kind == "consent" && !field.default_value.is_empty() {
                return err("Consent checkboxes cannot be checked by default.");
            }
            let mut values = HashSet::new();
            if field.options.len() > 100
                || (field.choice() && field.options.is_empty())
                || field.options.iter().any(|o| {
                    o.value.is_empty()
                        || !single_line(&o.value, 200)
                        || o.label.is_empty()
                        || !single_line(&o.label, 200)
                        || !values.insert(&o.value)
                })
            {
                return Err(format!(
                    "Provide 1-100 unique options for '{}'.",
                    field.label
                ));
            }
            if !field.decorative() && !field.default_value.is_empty() {
                let initial = if field.kind == "checkboxes" {
                    field.default_value.lines().map(str::to_owned).collect()
                } else {
                    vec![field.default_value.clone()]
                };
                validate_value(field, &initial)
                    .map_err(|m| format!("Invalid default for '{}': {m}", field.label))?;
            }
        }
        if self.status == "published"
            && !self
                .fields
                .iter()
                .any(|f| !f.decorative() && f.kind != "hidden")
        {
            return err("Add at least one visible input before publishing.");
        }
        if s.notify || s.confirmation {
            if !mail_ready {
                return err(
                    "Activate and configure the Mail plugin, or set ORD_SENDMAIL_PATH and ORD_MAIL_FROM on the server, before enabling email.",
                );
            }
            if s.sender_name.trim().is_empty() || !crate::mail::valid_header(&s.sender_name) {
                return err("Enter a sender name without control characters.");
            }
        }
        if s.notify
            && (!crate::mail::valid_address(&s.recipient)
                || s.subject.trim().is_empty()
                || !crate::mail::valid_header(&s.subject)
                || s.email_body.trim().is_empty()
                || !plain(&s.email_body, 20_000))
        {
            return err("Check the notification recipient, subject, and body.");
        }
        if s.notify && !s.reply_to.is_empty() {
            let field = s
                .reply_to
                .strip_prefix("{{fields.")
                .and_then(|v| v.strip_suffix("}}"));
            if !crate::mail::valid_address(&s.reply_to)
                && !field.is_some_and(|name| {
                    self.fields
                        .iter()
                        .any(|f| f.name == name && f.kind == "email")
                })
            {
                return err("Reply-to must be an email address or one email-field variable.");
            }
        }
        if s.confirmation
            && (!self
                .fields
                .iter()
                .any(|f| f.name == s.confirmation_field && f.kind == "email" && f.required)
                || s.confirmation_subject.trim().is_empty()
                || !crate::mail::valid_header(&s.confirmation_subject)
                || s.confirmation_body.trim().is_empty()
                || !plain(&s.confirmation_body, 20_000))
        {
            return err("Confirmation requires a required email field, a subject, and a body.");
        }
        let mut templates = Vec::new();
        if s.notify {
            templates.extend([&s.subject, &s.email_body]);
        }
        if s.confirmation {
            templates.extend([&s.confirmation_subject, &s.confirmation_body]);
        }
        for template in templates {
            validate_template(template, &self.fields)?;
        }
        Ok(())
    }
}

pub(super) fn validate_value(field: &Field, values: &[String]) -> Result<(), &'static str> {
    if field.decorative() {
        return Ok(());
    }
    if field.kind != "checkboxes" && values.len() > 1 {
        return Err("Only one value is allowed.");
    }
    let empty = values.is_empty() || values.iter().all(|v| v.trim().is_empty());
    if field.required && empty {
        return Err("This field is required.");
    }
    if empty {
        return Ok(());
    }
    let mut seen = HashSet::new();
    for value in values {
        if !seen.insert(value) {
            return Err("Duplicate choices are not allowed.");
        }
        if !plain(value, field.max_length) || value.chars().count() < field.min_length {
            return Err("The value is too short, too long, or contains invalid characters.");
        }
        if field.kind != "textarea" && !single_line(value, field.max_length) {
            return Err("Use a single line.");
        }
        if field.choice() && !field.options.iter().any(|o| o.value == *value) {
            return Err("Choose one of the available options.");
        }
        match field.kind.as_str() {
            "email" if !crate::mail::valid_address(value) => {
                return Err("Enter a valid email address.");
            }
            "phone"
                if value.len() > 50
                    || value.chars().filter(char::is_ascii_digit).count() < 3
                    || !value
                        .chars()
                        .all(|c| c.is_ascii_digit() || "+-(). /".contains(c)) =>
            {
                return Err("Enter a valid phone number.");
            }
            "number" => {
                let n = value
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .ok_or("Enter a valid number.")?;
                if field.min.is_some_and(|m| n < m) || field.max.is_some_and(|m| n > m) {
                    return Err("The number is outside the allowed range.");
                }
            }
            "date"
                if !valid_date(value)
                    || (!field.min_date.is_empty() && value < &field.min_date)
                    || (!field.max_date.is_empty() && value > &field.max_date) =>
            {
                return Err("Choose a valid date in the allowed range.");
            }
            "consent" if value != "1" => return Err("Check this box to give consent."),
            "hidden" if value != &field.default_value => {
                return Err("The hidden field was changed. Reload this form.");
            }
            _ => {}
        }
        let valid = match field.rule.as_str() {
            "letters" => value.chars().all(|c| c.is_alphabetic() || c == ' '),
            "alphanumeric" => value.chars().all(|c| c.is_alphanumeric() || c == ' '),
            "digits" => value.bytes().all(|c| c.is_ascii_digit()),
            _ => true,
        };
        if !valid {
            return Err("The value does not match the required format.");
        }
    }
    Ok(())
}

pub(super) type Posted = BTreeMap<String, Vec<String>>;
pub(super) type Errors = BTreeMap<String, String>;

pub(super) fn validate_answers(
    form: &FormDefinition,
    posted: &Posted,
) -> Result<Vec<Answer>, Errors> {
    let mut errors = Errors::new();
    let mut answers = Vec::new();
    for field in form.fields.iter().filter(|f| !f.decorative()) {
        let submitted = posted.get(&field.input_name()).cloned().unwrap_or_default();
        // Validate multiplicity before removing empty values; duplicate scalar
        // parameters must not be able to hide behind a blank value.
        if field.kind != "checkboxes" && submitted.len() > 1 {
            errors.insert(field.id.clone(), "Only one value is allowed.".into());
        }
        let values: Vec<String> = if field.kind == "hidden" {
            vec![field.default_value.clone()]
        } else {
            submitted
                .into_iter()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
                .collect()
        };
        if let Err(message) = validate_value(field, &values) {
            errors.insert(field.id.clone(), message.into());
        }
        let display = values
            .iter()
            .map(|v| {
                if field.kind == "consent" {
                    "Consent granted".to_owned()
                } else {
                    field
                        .options
                        .iter()
                        .find(|o| o.value == *v)
                        .map_or_else(|| v.clone(), |o| o.label.clone())
                }
            })
            .collect();
        answers.push(Answer {
            id: field.id.clone(),
            name: field.name.clone(),
            label: field.label.clone(),
            kind: field.kind.clone(),
            value: values,
            display,
        });
    }
    if errors.is_empty() {
        Ok(answers)
    } else {
        Err(errors)
    }
}

fn validate_template(template: &str, fields: &[Field]) -> Result<(), String> {
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let end = after
            .find("}}")
            .ok_or("Close all email template variables with }}.")?;
        let key = after[..end].trim();
        if !matches!(key, "form.name" | "submission.id" | "all_fields")
            && !key
                .strip_prefix("fields.")
                .is_some_and(|name| fields.iter().any(|f| f.name == name && !f.decorative()))
        {
            return Err(format!("Unknown email variable: {key}"));
        }
        rest = &after[end + 2..];
    }
    Ok(())
}

pub(super) fn interpolate(template: &str, form: &str, id: &str, answers: &[Answer]) -> String {
    let all = answers
        .iter()
        .map(|a| format!("{}: {}", a.label, a.display.join(", ")))
        .collect::<Vec<_>>()
        .join("\n");
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            break;
        };
        let key = after[..end].trim();
        let value = match key {
            "form.name" => form.to_owned(),
            "submission.id" => id.to_owned(),
            "all_fields" => all.clone(),
            _ => key
                .strip_prefix("fields.")
                .and_then(|name| answers.iter().find(|a| a.name == name))
                .map(|a| a.value.join(", "))
                .unwrap_or_default(),
        };
        out.push_str(&value);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

pub(super) fn csv_cell(value: &str) -> String {
    // Spreadsheet programs can execute cells beginning with a formula, even in quoted CSV.
    let prefix = if value
        .trim_start_matches(|c: char| c.is_whitespace() || c.is_control())
        .starts_with(['=', '+', '-', '@'])
        || value.starts_with(['\t', '\r', '\n'])
    {
        "'"
    } else {
        ""
    };
    format!("\"{prefix}{}\"", value.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn fixture() -> FormDefinition {
        FormDefinition {
            name: "Contact".into(),
            status: "published".into(),
            fields: vec![Field {
                id: "a".repeat(32),
                name: "email".into(),
                label: "Email".into(),
                kind: "email".into(),
                required: true,
                ..Field::default()
            }],
            ..FormDefinition::default()
        }
    }

    #[test]
    fn enforces_ids_names_choices_consent_and_ranges() {
        let mut form = fixture();
        assert!(form.validate(false).is_ok());
        form.fields.push(form.fields[0].clone());
        assert!(form.validate(false).is_err());
        form.fields.pop();
        let mut field = form.fields[0].clone();
        field.kind = "number".into();
        field.min = Some(2.0);
        field.max = Some(5.0);
        for value in ["NaN", "inf", "1", "6", ""] {
            assert!(validate_value(&field, &[value.into()]).is_err());
        }
        assert!(validate_value(&field, &["3.5".into()]).is_ok());
        field.kind = "select".into();
        field.options = vec![Choice {
            value: "one".into(),
            label: "First".into(),
        }];
        assert!(validate_value(&field, &["other".into()]).is_err());
        assert!(validate_value(&field, &["one".into(), "one".into()]).is_err());
        field.kind = "consent".into();
        assert!(validate_value(&field, &["true".into()]).is_err());
        assert!(validate_value(&field, &["1".into()]).is_ok());
        assert!(!valid_date("2026-02-30"));
        assert!(valid_date("2024-02-29"));
        for url in [
            "//evil.test",
            "/\\evil.test",
            "https://evil.test",
            "/ok\nbad",
        ] {
            assert!(!valid_redirect(url));
        }
    }

    #[test]
    fn snapshots_are_stable_and_templates_do_not_recursively_expand_input() {
        let mut form = fixture();
        let posted = Posted::from([(
            form.fields[0].input_name(),
            vec!["visitor@example.com".into()],
        )]);
        let answers = validate_answers(&form, &posted).unwrap();
        form.fields[0].label = "Changed".into();
        assert_eq!(answers[0].label, "Email");
        assert_eq!(answers[0].id, "a".repeat(32));
        assert_eq!(
            interpolate(
                "{{fields.email}} / {{form.name}}",
                "{{submission.id}}",
                "secret",
                &answers
            ),
            "visitor@example.com / {{submission.id}}"
        );
        assert!(csv_cell(" =HYPERLINK(\"bad\")").starts_with("\"'"));
        assert!(csv_cell("\t@SUM(1)").starts_with("\"'"));
    }
}
