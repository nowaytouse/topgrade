//! Bounded public metadata. A provider owns its deadline and any safe retry.
//! The default is an empty redirect allowlist, including all advisory POSTs.
use color_eyre::eyre::Result;
use reqwest::{
    blocking::{Client, ClientBuilder, Response},
    header::{CONTENT_RANGE, LOCATION},
};
use std::time::Duration;
#[cfg(windows)]
pub(crate) use studio_core::https::GITHUB_ASSETS;
use studio_core::https::{BodySize, admit};

pub(crate) fn client(timeout: Duration, redirects: &'static [&'static str]) -> Result<Client> {
    Ok(ClientBuilder::from(studio_core::https::builder(timeout, redirects))
        .timeout(timeout)
        .build()?)
}

pub(crate) fn retry_read<T>(mut get: impl FnMut() -> Result<T>, wait: impl Fn(Duration)) -> Result<T> {
    for attempt in 1..=3 {
        crate::ctrlc::check()?;
        let result = get();
        crate::ctrlc::check()?;
        let Err(err) = &result else { return result };
        let Some(delay) = studio_core::https::retry_delay(attempt, err.as_ref()) else {
            return result;
        };
        eprintln!("Public read {attempt}/3 failed. Retrying the GET.");
        wait(delay);
    }
    unreachable!()
}

pub(crate) fn checked(reply: reqwest::Result<Response>, limit: u64) -> Result<Response> {
    crate::ctrlc::check()?;
    if let Ok(response) = &reply {
        studio_core::https::check_backoff(response.status(), response.headers(), Duration::from_secs(1))?;
    }
    let reply = reply
        .and_then(Response::error_for_status)
        .map_err(reqwest::Error::without_url)?;
    admit(
        reply.status(),
        reply.headers().contains_key(CONTENT_RANGE),
        reply.headers().contains_key(LOCATION),
        reply.content_length(),
        limit,
    )?;
    Ok(reply)
}

pub(crate) fn bytes(reply: reqwest::Result<Response>, limit: u64) -> Result<Vec<u8>> {
    let response = checked(reply, limit)?;
    let mut bytes = Vec::new();
    copy_response(response, &mut bytes, limit)?;
    Ok(bytes)
}

pub(crate) fn copy_response(response: Response, output: &mut impl std::io::Write, limit: u64) -> Result<()> {
    let expected = response.content_length();
    copy_body(response, output, expected, limit)
}

fn copy_body(
    mut input: impl std::io::Read,
    output: &mut impl std::io::Write,
    expected: Option<u64>,
    limit: u64,
) -> Result<()> {
    let mut size = BodySize::new(expected, limit);
    let mut buffer = [0u8; 32 * 1024];
    loop {
        crate::ctrlc::check()?;
        let n = match input.read(&mut buffer) {
            Ok(n) => n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        crate::ctrlc::check()?;
        if n == 0 {
            break;
        }
        size.accept(&buffer[..n])?;
        output.write_all(&buffer[..n])?;
    }
    size.finish()?;
    Ok(())
}

#[test]
fn transfers_enforce_declared_and_streamed_sizes_before_writing() -> Result<()> {
    for (len, declared, ok) in [
        (0, None, false),
        (2, Some(3), false),
        (3, Some(2), false),
        (3, Some(3), true),
        (3, None, true),
        (4, None, false),
    ] {
        let mut output = Vec::new();
        let bytes = vec![1u8; len];
        let result = copy_body(bytes.as_slice(), &mut output, declared, 3);
        assert_eq!(result.is_ok(), ok);
        assert!(output.len() <= declared.unwrap_or(3) as usize);
        if ok {
            assert_eq!(output, bytes);
        }
    }
    let mut output = Vec::new();
    let data = vec![3; 32769];
    assert!(copy_body(data.as_slice(), &mut output, None, 32768).is_err());
    assert_eq!(output.len(), 32768);
    Ok(())
}

#[test]
fn partial_documents_and_redirects_never_become_release_metadata() -> Result<()> {
    use reqwest::StatusCode as Code;
    for code in [
        Code::NO_CONTENT,
        Code::PARTIAL_CONTENT,
        Code::FOUND,
        Code::NOT_MODIFIED,
        Code::BAD_GATEWAY,
    ] {
        assert!(admit(code, false, false, None, 128).is_err());
    }
    assert!(admit(Code::OK, true, false, None, 128).is_err());
    assert!(admit(Code::OK, false, true, None, 128).is_err());
    assert!(admit(Code::OK, false, false, Some(129), 128).is_err());
    admit(Code::OK, false, false, None, 128)?;
    admit(Code::OK, false, false, Some(128), 128)?;
    Ok(())
}
