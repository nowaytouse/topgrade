use super::{env_path, field, scoop_root};
use crate::{
    execution_context::RunType,
    executor::Executor,
    steps::ollama::{Server, pull_batch, pull_model, wait_ready},
};
use color_eyre::eyre::{Context, Result, ensure, eyre};
use reqwest::{blocking::Client, redirect::Policy};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Seek, SeekFrom, Write},
    os::windows::process::CommandExt,
    time::Duration,
};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const PORT: u16 = 11434;
const TIMEOUT: Duration = Duration::from_secs(2);

fn api(client: &Client, host: &str, path: &str, timeout: Duration) -> Result<Option<Value>> {
    crate::ctrlc::check()?;
    let response = match client
        .get(format!("http://{host}/api/{path}"))
        .timeout(timeout.min(TIMEOUT))
        .send()
    {
        Ok(response) => response,
        Err(error) if error.is_connect() || error.is_timeout() => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        response.status().is_success(),
        "Unexpected local Ollama API status {}",
        response.status()
    );
    let bytes = crate::input::bounded(response, studio_core::MAX_INPUT_BYTES)?;
    Ok(Some(crate::strict_json::parse(&bytes)?))
}

fn healthy(client: &Client, host: &str, timeout: Duration) -> Result<Option<()>> {
    let Some(info) = api(client, host, "version", timeout)? else {
        return Ok(None);
    };
    ensure!(
        !field(&info, "version")?.trim().is_empty(),
        "Missing local Ollama version"
    );
    Ok(Some(()))
}

fn model_names(tags: &Value) -> Result<Vec<String>> {
    let list = tags["models"]
        .as_array()
        .ok_or_else(|| eyre!("Invalid Ollama model inventory"))?;
    let raw = list
        .iter()
        .map(|item| field(item, "name"))
        .collect::<Result<Vec<_>>>()?;
    let mut names = studio_core::ollama::model_names(raw).map_err(|e| eyre!(e))?;
    names.sort_unstable();
    Ok(names)
}

pub(super) fn models(mode: RunType, check: bool) -> Result<Value> {
    let exe = scoop_root()?.join("apps/ollama/current/ollama.exe");
    update_local(mode, check, &exe, &env_path("LOCALAPPDATA")?.join("Topgrade"), PORT)
}

fn update_local(mode: RunType, check: bool, exe: &std::path::Path, logs: &std::path::Path, port: u16) -> Result<Value> {
    let host = format!("127.0.0.1:{port}");
    ensure!(exe.is_file(), "Missing Scoop Ollama installation");
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(TIMEOUT)
        .build()?;
    fs::create_dir_all(logs)?;
    crate::input::check_dir(logs, true)?;
    let mut journal = studio_core::locking::lock_private_state(&logs.join("Update-OllamaModels.log"))?;
    journal.seek(SeekFrom::End(0))?;
    let mut server = None;
    let run = format!(
        "OllamaModels-{}-{}",
        chrono::Utc::now().timestamp_millis(),
        std::process::id()
    );

    let command = || -> Result<Executor> {
        let mut command = mode.execute(exe);
        let (Executor::Wet(raw) | Executor::Damp(raw)) = &mut command else {
            return Err(eyre!("Unexpected dry-run child process"));
        };
        raw.env("OLLAMA_HOST", &host).creation_flags(0x08000000);
        Ok(command)
    };
    let log =
        |operation: &str, stream: &str| fs::File::create_new(logs.join(format!("{run}.{operation}.{stream}.log")));
    if healthy(&client, &host, TIMEOUT)?.is_none() {
        ensure!(!check, "Local Ollama server is unavailable for inspection");
        let mut sys = System::new()?;
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
        );
        let existing = sys.processes().values().any(|p| {
            p.name().eq_ignore_ascii_case("ollama.exe")
                && (p.cmd().is_empty() || p.cmd().iter().any(|s| s.eq_ignore_ascii_case("serve")))
        });

        if !existing {
            let mut start = command()?;
            if let Executor::Wet(raw) | Executor::Damp(raw) = &mut start {
                raw.stdout(log("server", "stdout")?).stderr(log("server", "stderr")?);
            }
            server = Some(Server::start(&mut start)?);
        }
        wait_ready(server.as_mut(), Duration::from_secs(15), |remaining| {
            healthy(&client, &host, remaining)
        })?;
    }
    let inventory = || {
        model_names(
            &api(&client, &host, "tags", TIMEOUT)?.ok_or_else(|| eyre!("Lost connection to the Ollama server"))?,
        )
    };
    let names = inventory()?;
    writeln!(journal, "{run}: {} installed models, check_only={check}", names.len())?;
    let updated = if check {
        0
    } else {
        pull_batch(
            &names,
            inventory,
            |index, name| {
                let operation = format!("pull-{index}");
                let out = pull_model(
                    &mut command()?,
                    name,
                    log(&operation, "stdout")?,
                    log(&operation, "stderr")?,
                )?;
                writeln!(journal, "{run}: {operation} returned {}", out.status)?;
                Ok(out)
            },
            false,
        )
        .wrap_err_with(|| format!("See local Ollama logs for {run}"))?
    };
    if let Some(server) = server.as_mut() {
        server.stop()?;
    }
    Ok(json!({"status":"Verified","installed":names.len(),"pulled":updated}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::CommandExt as _;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::mpsc,
        thread,
    };

    // An ephemeral loopback port and an isolated executable. No request is
    // made to the actual local entry point, even when that server is live.
    #[test]
    fn scoped_profile_rechecks_api_and_keeps_local_failures_strict() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let src = temp.path().join("fixture.rs");
        let exe = temp.path().join("fixture.exe");
        fs::write(
            &src,
            r#"
fn main(){
    let exe=std::env::current_exe().unwrap();
    let root=exe.parent().unwrap();
    assert_eq!(std::env::args().skip(1).collect::<Vec<_>>(),["pull","family:tag"]);
    println!("{}",std::env::var("OLLAMA_HOST").unwrap());
    if root.join("fail").exists(){
        eprintln!("Error: pull model manifest: file does not exist");
        std::process::exit(1);
    }
}
"#,
        )?;
        RunType::Wet
            .execute(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .arg(&src)
            .arg("-o")
            .arg(&exe)
            .status_checked()?;
        for case in ["success", "check", "invalid", "drift", "missing"] {
            let listener = TcpListener::bind(("127.0.0.1", 0))?;
            let port = listener.local_addr()?.port();
            listener.set_nonblocking(true)?;
            let logs = temp.path().join(case);
            if case == "missing" {
                fs::write(temp.path().join("fail"), "true")?;
            }
            let (stop, rx) = mpsc::channel::<()>();
            let server = thread::spawn(move || -> std::io::Result<usize> {
                let mut tags = 0;
                while let Err(mpsc::TryRecvError::Empty) = rx.try_recv() {
                    let mut client = match listener.accept() {
                        Ok((client, _)) => client,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                    // Accepted sockets inherit nonblocking mode on Winsock.
                    client.set_nonblocking(false)?;
                    client.set_read_timeout(Some(TIMEOUT))?;
                    let mut reader = BufReader::new(&client);
                    let mut request = String::new();
                    reader.read_line(&mut request)?;
                    for header in reader.lines() {
                        if header?.is_empty() {
                            break;
                        }
                    }
                    let body = if request.starts_with("GET /api/version ") {
                        r#"{"version":"fixture"}"#
                    } else {
                        assert!(request.starts_with("GET /api/tags "));
                        tags += 1;
                        match case {
                            "invalid" => r#"{"models":[],"models":[]}"#,
                            "drift" if tags == 3 => r#"{"models":[]}"#,
                            _ => r#"{"models":[{"name":"family:tag"},{"name":"family:tag"}]}"#,
                        }
                    };
                    write!(
                        client,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )?;
                }
                Ok(tags)
            });
            let result = update_local(RunType::Wet, case == "check", &exe, &logs, port);
            drop(stop);
            let queries = server.join().unwrap()?;
            assert_eq!(result.is_ok(), matches!(case, "success" | "check"), "{case} {result:?}");
            let (readbacks, pulls) = match case {
                "check" | "invalid" => (1, 0),
                "missing" => (2, 1),
                _ => (3, 1),
            };
            assert_eq!(queries, readbacks, "{case}");
            let captured = fs::read_dir(&logs)?
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .filter(|path| path.to_string_lossy().ends_with(".stdout.log"))
                .collect::<Vec<_>>();
            assert_eq!(captured.len(), pulls, "{case}");
            for file in captured {
                assert_eq!(fs::read_to_string(file)?.trim(), format!("127.0.0.1:{port}"));
            }
        }
        Ok(())
    }

    #[test]
    fn reject_unexpected_model_names_before_any_pull() {
        assert!(model_names(&json!({"models":[{"name":"family:tag"},{"name":"--remote"}]})).is_err());
        assert_eq!(
            model_names(&json!({"models":[{"name":"family:tag"},{"name":"family:tag"}]}))
                .unwrap()
                .len(),
            1
        );
    }
}
