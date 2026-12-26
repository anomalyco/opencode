use opencode_util::path::Flavor;
use opencode_util::{bail, err, error, json_object, time::Zone};
use std::io::{IsTerminal, Write};
use std::process::{Command, Stdio};

use opencode_api::client::Client;
use opencode_api::error::Error as ApiError;
use opencode_api::generated::types::{
    AbsolutePath, ExperimentalSessionExportInput, LocationGetInput, LocationQueryInput, ProjectID, SessionListInput,
    SessionListInputOrder, SessionRemoveInput,
};
use serde_json::Value;

use super::Context;
use super::client::{block_on, connect, pretty};
use crate::args::{
    SessionArgs, SessionCommand, SessionDeleteArgs, SessionExportArgs, SessionImportArgs, SessionListArgs,
    SessionListFormat,
};
use crate::output::{Exit, print};
use crate::prompt::{self, Choice, Output};

pub fn run(context: &Context, args: &SessionArgs) -> error::Result<()> {
    match &args.command {
        None => crate::help::print(&["session"]),
        Some(SessionCommand::List(args)) => caught(list(context, args)),
        Some(SessionCommand::Delete(args)) => caught(delete(context, args)),
        Some(SessionCommand::Export(args)) => caught(export(context, args)),
        Some(SessionCommand::Import(args)) => import(context, args),
    }
}

// List, delete and export print the bare failure message; import propagates the handler error.
fn caught(result: error::Result<()>) -> error::Result<()> {
    let Err(error) = result else { return Ok(()) };
    if error.is::<Exit>() {
        return Err(error);
    }
    eprintln!("{}", opencode_tui_ui::terminal_text(&message(&error)));
    Err(Exit(1).into())
}

fn list(context: &Context, args: &SessionListArgs) -> error::Result<()> {
    let sessions = block_on(async {
        let server = connect(context).await?;
        let project = if args.all {
            None
        } else {
            location(&server.client, &cwd()?).await?["project"]["id"].as_str().map(ProjectID::from)
        };
        let input = SessionListInput {
            limit: Some(args.max_count.map_or(100, i64::from)),
            order: Some(SessionListInputOrder::Desc),
            parent_id: Some(None),
            project,
            ..Default::default()
        };
        Ok::<_, error::Error>(data(server.client.json(Client::session_list_call(&input)?).await?))
    })??;
    if args.format == SessionListFormat::Table && sessions.is_empty() {
        return Ok(());
    }
    let output = match args.format {
        SessionListFormat::Json => pretty(&Value::Array(sessions.iter().map(summary).collect::<Vec<_>>()))?,
        SessionListFormat::Table => table(&sessions, args.all) + "\n",
    };
    if !std::io::stdout().is_terminal() || args.max_count.is_some() || args.format == SessionListFormat::Json {
        return print(&output);
    }
    page(&output)
}

// `less -R -S` (the system `more.com` on Windows) reads the list on stdin and draws on the terminal; without it, the
// list is printed.
fn page(output: &str) -> error::Result<()> {
    let system_root = std::env::var("SYSTEMROOT").or_else(|_| std::env::var("windir")).ok();
    let (program, args) = pager(std::env::consts::OS, system_root.as_deref());
    let Ok(mut pager) = Command::new(program).args(args).stdin(Stdio::piped()).spawn() else {
        return print(output);
    };
    // Quitting `less` before it read everything closes the pipe; that is not an error.
    if let Some(mut stdin) = pager.stdin.take() {
        let _ = stdin.write_all(output.as_bytes());
    }
    crate::signals::wait_child("stop pager", pager, true)?;
    Ok(())
}

// Use the system pager's absolute path: `cmd /c more` also searches the project directory.
fn pager(os: &str, system_root: Option<&str>) -> (String, &'static [&'static str]) {
    match os {
        "windows" => (format!(r"{}\System32\more.com", system_root.unwrap_or(r"C:\Windows")), &[]),
        _ => ("less".to_owned(), &["-R", "-S"]),
    }
}

// The JSON format's fields; a missing one stays missing, as `JSON.stringify` drops `undefined`.
fn summary(session: &Value) -> Value {
    json_object! {
        "id"?: session.get("id"),
        "title"?: session.get("title"),
        "updated"?: session.pointer("/time/updated"),
        "created"?: session.pointer("/time/created"),
        "projectId"?: session.get("projectID"),
        "directory"?: session.pointer("/location/directory"),
    }
}

fn table(sessions: &[Value], directories: bool) -> String {
    sessions
        .iter()
        .map(|session| {
            let title = session["title"].as_str().unwrap_or("Untitled session").replace(['\r', '\n', '\t'], " ");
            let title = opencode_tui_ui::terminal_text(&title);
            let row = format!("{}\t{title}\t{}", text(&session["id"]), locale_string(&session["time"]["updated"]));
            if !directories {
                return row;
            }
            let directory = text(&session["location"]["directory"]).replace(['\r', '\n', '\t'], " ");
            let directory = opencode_tui_ui::terminal_text(&directory);
            format!("{row}\t{directory}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn delete(context: &Context, args: &SessionDeleteArgs) -> error::Result<()> {
    block_on(async {
        let server = connect(context).await?;
        Ok::<_, error::Error>(
            server.client.session_remove(&SessionRemoveInput { session_id: args.session_id.clone().into() }).await?,
        )
    })??;
    print(&format!("Session {} deleted\n", args.session_id))
}

fn export(context: &Context, args: &SessionExportArgs) -> error::Result<()> {
    if args.session.is_none() && !std::io::stdin().is_terminal() {
        bail!("Pass a session ID when running without an interactive terminal");
    }
    let data = block_on(async {
        let server = connect(context).await?;
        let session = match &args.session {
            Some(session) => session.clone(),
            None => match pick(&server.client).await? {
                Some(session) => session,
                None => return Ok::<_, error::Error>(None),
            },
        };
        let input = ExperimentalSessionExportInput { session_id: session.into(), sanitize: Some(args.sanitize) };
        let mut response: Value = server.client.json(Client::experimental_session_export_call(&input)?).await?;
        Ok::<_, error::Error>(Some(response["data"].take()))
    })??;
    match data {
        Some(data) => print(&pretty(&data)?),
        None => Ok(()),
    }
}

// The picker of the 50 newest top-level sessions in this directory, drawn on stderr. `None` ends the
// command quietly: no sessions, or no option matched the search.
async fn pick(client: &Client) -> error::Result<Option<String>> {
    let output = Output::Stderr;
    output.intro("Export session");
    let location = location(client, &cwd()?).await?;
    let input = SessionListInput {
        limit: Some(50),
        order: Some(SessionListInputOrder::Desc),
        parent_id: Some(None),
        directory: location["directory"].as_str().map(AbsolutePath::from),
        ..Default::default()
    };
    let sessions = data(client.json(Client::session_list_call(&input)?).await?);
    if sessions.is_empty() {
        output.log("No sessions found", &prompt::red(prompt::S_ERROR()));
        output.outro("Done");
        return Ok(None);
    }
    let choices = sessions
        .iter()
        .map(|session| {
            let id = text(&session["id"]);
            let label = session["title"].as_str().map_or(id.clone(), str::to_owned);
            let tail = id.chars().rev().take(8).collect::<Vec<_>>();
            let hint = format!(
                "{} - {}",
                locale_string(&session["time"]["updated"]),
                tail.into_iter().rev().collect::<String>()
            );
            Choice::new(id, label).hint(hint)
        })
        .collect();
    let selected = prompt::autocomplete("Select session to export", choices).max_items(10).output(output).prompt();
    let Ok(selected) = selected else {
        output.cancel("Cancelled");
        return Err(Exit(130).into());
    };
    output.outro("Exporting session...");
    Ok(selected)
}

fn import(context: &Context, args: &SessionImportArgs) -> error::Result<()> {
    let text = block_on(read(&args.file))?.map_err(|error| err!("Failed to read session data: {error:#}"))?;
    let Value::Object(mut body) = serde_json::from_str::<Value>(&text)? else {
        bail!("Expected an object, got {}", text.trim());
    };
    let directory = match &args.directory {
        Some(directory) => import_directory(Flavor::NATIVE, directory, cwd)?,
        None => cwd()?,
    };
    let imported = block_on(async {
        let server = connect(context).await?;
        let location = location(&server.client, &directory).await?;
        // A `location` in the file keeps its place and takes the new value, as the TS spread does.
        body.insert("location".to_owned(), serde_json::json!({ "directory": location["directory"] }));
        // The file goes as it is, unknown fields included.
        let mut call = Client::experimental_session_import_call(&Default::default())?;
        call.json(&body)?;
        // TS reads the raw response, so a declared error prints its status text, as an undeclared one does.
        let status = match server.client.json::<Value>(call).await {
            Ok(response) => return Ok::<_, error::Error>(Some(text_of(&response["data"]["id"])?)),
            Err(ApiError::UnexpectedStatus { status }) => status,
            Err(ApiError::Declared(error)) => error.status,
            Err(error) => return Err(error.into()),
        };
        if status == 409 {
            return Ok(None);
        }
        bail!(
            "Failed to import session: {}",
            reqwest::StatusCode::from_u16(status).ok().and_then(|status| status.canonical_reason()).unwrap_or_default()
        )
    })??;
    match imported {
        Some(id) => print(&format!("Imported session: {id}\n")),
        None => {
            eprintln!("Session already exists");
            Ok(())
        }
    }
}

async fn read(file: &str) -> error::Result<String> {
    if !file.starts_with("http://") && !file.starts_with("https://") {
        // Bun's wording for the common failures; others keep the OS message.
        return std::fs::read_to_string(file).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => {
                err!("ENOENT: no such file or directory, open '{file}'")
            }
            std::io::ErrorKind::PermissionDenied => {
                err!("EACCES: permission denied, open '{file}'")
            }
            _ => error.into(),
        });
    }
    // reqwest parses the URL too; other parse errors keep its wording.
    if let Err(error @ opencode_api::js::UrlError::NonAsciiHost(_)) = opencode_api::js::parse_url(file) {
        return Err(error.into());
    }
    let response = opencode_api::transport::fetch(opencode_api::transport::http_client().get(file)).await?;
    if !response.status().is_success() {
        bail!("Failed to fetch session data: {}", response.status().canonical_reason().unwrap_or_default());
    }
    Ok(response.text().await?)
}

fn text_of(value: &Value) -> error::Result<String> {
    value.as_str().map(str::to_owned).ok_or_else(|| err!("The server answered the import without a session ID"))
}

async fn location(client: &Client, directory: &str) -> Result<Value, ApiError> {
    let input = LocationGetInput { location: Some(LocationQueryInput { directory: Some(directory.to_owned()) }) };
    client.json(Client::location_get_call(&input)?).await
}

fn data(mut response: Value) -> Vec<Value> {
    match response["data"].take() {
        Value::Array(items) => items,
        _ => Vec::new(),
    }
}

// `path.resolve(directory)`, which reads the working directory only when `directory` names no complete root: a
// relative path, or on Windows `\x`, which takes the working directory's drive.
fn import_directory(
    flavor: Flavor,
    directory: &str,
    cwd: impl FnOnce() -> error::Result<String>,
) -> error::Result<String> {
    if flavor.is_absolute(directory) && flavor.root(directory) != "\\" {
        return Ok(flavor.resolve(&[directory]));
    }
    Ok(flavor.resolve(&[&cwd()?, directory]))
}

fn cwd() -> error::Result<String> {
    Ok(std::env::current_dir()?.to_string_lossy().into_owned())
}

// `errorMessage`: a declared error's message, else the `ClientError` message (`reason: detail`).
fn message(error: &error::Error) -> String {
    match error.downcast_ref::<ApiError>().and_then(ApiError::declared) {
        Some(declared) => declared.message.clone().unwrap_or_default(),
        None => format!("{error:#}"),
    }
}

// A value in a template string: a string as it is, a missing field as `undefined`.
fn text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Null => "undefined".to_owned(),
        value => value.to_string(),
    }
}

/// `new Date(ms).toLocaleString()` as Bun writes it: `en-US` in the local time zone, whatever `LANG`
/// says, for example `11/4/2025, 4:04:05 PM`.
fn locale_string(value: &Value) -> String {
    let Some(time) = value.as_f64().and_then(|ms| Zone::Local.at(ms as i64)) else { return "Invalid Date".to_owned() };
    time.locale_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn import_rejects_a_non_ascii_host_before_fetching() {
        for url in ["https://Bücher.example/s.json", "https://%42%C3%BCcher.example/s.json"] {
            assert_eq!(
                block_on(read(url)).unwrap().unwrap_err().to_string(),
                format!("{url}: a host name must be ASCII; write an international name in its punycode (xn--) form")
            );
        }
    }

    #[test]
    fn an_import_directory_reads_the_working_directory_only_when_path_resolve_does() {
        let gone = || -> error::Result<String> { bail!("the working directory was deleted") };
        let p = Flavor::Posix;
        assert_eq!(import_directory(p, "/w/x/../y", gone).unwrap(), "/w/y");
        assert!(import_directory(p, "y", gone).is_err());
        assert_eq!(import_directory(p, "y", || Ok("/w".to_owned())).unwrap(), "/w/y");
        let w = Flavor::Windows;
        assert_eq!(import_directory(w, "C:/x", gone).unwrap(), "C:\\x");
        assert_eq!(import_directory(w, "//srv/share/x", gone).unwrap(), "\\\\srv\\share\\x");
        assert!(import_directory(w, "\\x", gone).is_err());
        assert_eq!(import_directory(w, "C:x", || Ok("C:\\w".to_owned())).unwrap(), "C:\\w\\x");
        assert_eq!(import_directory(w, "\\x", || Ok("D:\\w".to_owned())).unwrap(), "D:\\x");
    }

    #[test]
    fn the_windows_pager_is_the_system_more() {
        assert_eq!(pager("windows", Some(r"D:\Win")), (r"D:\Win\System32\more.com".to_owned(), &[][..]));
        assert_eq!(pager("windows", None).0, r"C:\Windows\System32\more.com");
        assert_eq!(pager("linux", None), ("less".to_owned(), &["-R", "-S"][..]));
    }

    #[test]
    fn summary_drops_missing_fields_and_keeps_order() {
        let session = json!({
            "id": "ses_a", "projectID": "prj_1",
            "time": { "created": 1, "updated": 2 },
            "location": { "directory": "/w" },
        });
        assert_eq!(
            serde_json::to_string(&summary(&session)).unwrap(),
            r#"{"id":"ses_a","updated":2,"created":1,"projectId":"prj_1","directory":"/w"}"#
        );
    }

    #[test]
    fn table_adds_the_directory_only_when_requested() {
        let session = json!({
            "id": "ses_a",
            "title": "Fix\tparser",
            "time": { "updated": 1_762_268_645_123_u64 },
            "location": { "directory": "/srv/\u{1b}[31mapp\tone" },
        });

        let with_directory = table(std::slice::from_ref(&session), true);
        let fields: Vec<&str> = with_directory.split('\t').collect();
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0], "ses_a");
        assert_eq!(fields[1], "Fix parser");
        assert_eq!(fields[3], "/srv/app one");

        let without_directory = table(std::slice::from_ref(&session), false);
        assert_eq!(without_directory.split('\t').count(), 3);
    }

    #[test]
    fn locale_string_is_en_us() {
        let text = locale_string(&json!(1_762_268_645_123_u64));
        let pattern = regex::Regex::new(r"^\d{1,2}/\d{1,2}/2025, \d{1,2}:\d{2}:\d{2} (AM|PM)$");
        assert!(pattern.unwrap().is_match(&text), "{text}");
    }
}
