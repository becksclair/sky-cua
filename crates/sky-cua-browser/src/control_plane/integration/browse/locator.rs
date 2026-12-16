//! One selector for Browse 0.4's live query and strict input engines.
//! Only the service can construct the count program. Actions never count first.
use super::*;

fn keys(value: &Value, allowed: &[&str]) -> Result<()> {
    ensure!(
        value
            .as_object()
            .is_some_and(|obj| obj.keys().all(|k| allowed.contains(&k.as_str()))),
        "Unsupported Browse locator fields"
    );
    Ok(())
}

fn literal(value: &Value) -> Result<&str> {
    let text = value
        .as_str()
        .context("Browse locators require literal strings")?;
    // target::frame_parts splits on >> even inside quoted strings.
    ensure!(
        !text.contains(">>") && !text.chars().any(char::is_control),
        "Unsupported Browse locator delimiter or control character"
    );
    Ok(text)
}

fn selector_step(step: &Value) -> Result<String> {
    keys(step, &["kind", "args", "parent"])?;
    let args = step["args"]
        .as_array()
        .context("Missing Browse locator arguments")?;
    ensure!(
        (1..=2).contains(&args.len()),
        "Invalid Browse locator arguments"
    );
    let value = literal(&args[0])?;
    let kind = field(step, "kind")?;
    let empty = json!({});
    let opts = args.get(1).unwrap_or(&empty);
    keys(
        opts,
        match kind {
            "getByRole" => &["name", "exact"],
            "getByText" | "getByLabel" | "getByPlaceholder" => &["exact"],
            _ => &[],
        },
    )?;
    let exact = match opts.get("exact") {
        None => false,
        Some(v) => v.as_bool().context("Invalid Browse locator exact option")?,
    };
    let suffix = if exact { 's' } else { 'i' };
    let quoted = serde_json::to_string(value)?;
    Ok(match kind {
        "locator" | "frameLocator" => {
            ensure!(!value.trim().is_empty(), "Empty Browse CSS locator");
            let frame = if kind == "frameLocator" {
                " >> internal:control=enter-frame"
            } else {
                ""
            };
            format!("css={value}{frame}")
        }
        "getByRole" => {
            ensure!(
                !value.is_empty() && value.bytes().all(|c| c.is_ascii_lowercase() || c == b'-'),
                "Invalid Browse role"
            );
            let mut role = format!("internal:role={value}");
            if let Some(name) = opts.get("name") {
                let name = serde_json::to_string(literal(name)?)?;
                role.push_str(&format!("[name={name}{suffix}]"));
            }
            role
        }
        "getByLabel" => format!("internal:label={quoted}{suffix}"),
        "getByText" => format!("internal:text={quoted}{suffix}"),
        "getByPlaceholder" => format!("internal:attr=[placeholder={quoted}{suffix}]"),
        "getByTestId" => format!("internal:testid=[data-testid={quoted}s]"),
        _ => bail!("Unsupported Browse locator kind"),
    })
}

fn selector(params: &Value, click: bool) -> Result<String> {
    let mut allowed = vec![
        "type",
        "browser_id",
        "tab_id",
        "locator",
        "session_id",
        "turn_id",
        "thread_id",
        "request_meta",
        "_meta",
    ];
    if click {
        allowed.extend(["timeoutMs", "button", "modifiers", "force"]);
    }
    keys(params, &allowed)?;
    let mut step = &params["locator"];
    ensure!(
        step["kind"] != "frameLocator",
        "Browse requires a locator inside the frame"
    );
    let mut parts = vec![selector_step(step)?];
    while let Some(parent) = step.get("parent") {
        parts.push(selector_step(parent)?);
        step = parent;
    }
    parts.reverse();
    Ok(parts.join(" >> "))
}

pub(super) async fn count(session: &mut Session, tab: &Tab, params: &Value) -> Result<Value> {
    let argument = serde_json::to_string(&selector(params, false)?)?;
    let code = format!("return await page.locator({argument}).count()");
    let args = json!({"tab":tab.handle(),"code":code,"timeoutMs":10000});
    let result = session.client.call("execute", args, false).await?;
    // execute renders tab, result, then optional warnings/page details as
    // blank-line separated sections. Never search page text for a number.
    let mut sections = result
        .as_str()
        .context("Missing Browse count")?
        .split("\n\n");
    ensure!(
        sections.next() == Some(format!("tab: {}", tab.number).as_str()),
        "Wrong Browse count target"
    );
    let count = sections
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .context("Invalid Browse count")?;
    Ok(json!(count))
}

pub(super) fn click_args(params: &Value, args: &mut Value) -> Result<()> {
    args["selector"] = json!(selector(params, true)?);
    ensure!(
        params.get("button").is_none_or(Value::is_string),
        "Invalid Browse locator button"
    );
    if let Some(timeout) = params.get("timeoutMs") {
        ensure!(
            timeout.as_u64().is_some_and(|ms| ms <= 10_000),
            "Browse click timeout must be 0–10000 ms"
        );
        args["timeout"] = timeout.clone();
    }
    if let Some(force) = params.get("force") {
        ensure!(force.is_boolean(), "Invalid Browse force option");
        args["force"] = force.clone();
    }
    Ok(())
}
