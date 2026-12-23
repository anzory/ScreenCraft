use anyhow::{bail, ensure, Result};
use screencraft_control::{StreamMode, StreamProfile};
use url::Url;

fn mode_name(mode: StreamMode) -> Result<&'static str> {
    Ok(match mode {
        StreamMode::Rtmp => "rtmp",
        StreamMode::Rtmps => "rtmps",
        StreamMode::Srt => "srt",
        _ => bail!("not a network profile"),
    })
}
fn parse(mode: StreamMode, raw: &str) -> Result<Url> {
    ensure!(!raw.chars().any(|c| c.is_whitespace() || c.is_control()));
    let url = Url::parse(raw)?;
    ensure!(
        url.scheme() == mode_name(mode)?
            && url.host().is_some()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.port() != Some(0)
    );
    if mode == StreamMode::Srt {
        ensure!(url.port().is_some() && url.path().is_empty() && url.query().is_none());
    } else {
        ensure!(url
            .path()
            .strip_prefix('/')
            .and_then(|s| s.split_once('/'))
            .is_some_and(|(app, key)| !app.is_empty() && !key.is_empty()));
    }
    Ok(url)
}

#[cfg(any(windows, target_os = "macos"))]
fn entry(service: &str, name: &str) -> Result<keyring::Entry> {
    #[cfg(windows)]
    return Ok(keyring::Entry::new_with_target(
        &format!("{name}@{service}"),
        service,
        name,
    )?);
    #[cfg(target_os = "macos")]
    return Ok(keyring::Entry::new(service, name)?);
}

pub fn load(profile: &StreamProfile) -> Result<Url> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let service = format!("ScreenCraft.stream.{}", mode_name(profile.mode)?);
        let name = &profile.name;
        let password = match entry(&service, name)?.get_password() {
            Ok(p) => p,
            #[cfg(windows)]
            Err(keyring::Error::NoEntry) => {
                // The original Windows backend could keep one profile under the bare
                // service name. Never use another profile's destination.
                use keyring::{credential::CredentialApi, windows::WinCredential};
                let old = WinCredential::new_with_target(Some(&service), &service, name)?
                    .get_credential()?;
                ensure!(old.username == *name);
                old.get_password()?
            }
            Err(e) => return Err(e.into()),
        };
        parse(profile.mode, &password)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    bail!(
        "native credential storage unavailable for {}",
        mode_name(profile.mode)?
    )
}

pub fn configure(mode: &str, name: &str) -> Result<()> {
    let mode = match mode {
        "rtmp" => StreamMode::Rtmp,
        "rtmps" => StreamMode::Rtmps,
        "srt" => StreamMode::Srt,
        _ => bail!("invalid protocol"),
    };
    let profile = StreamProfile {
        name: name.into(),
        mode,
        ..Default::default()
    };
    ensure!(profile.validate().is_ok());
    let raw = rpassword::prompt_password("Destination URL including key (hidden): ")?;
    parse(mode, raw.trim())?;
    #[cfg(any(windows, target_os = "macos"))]
    {
        let service = format!("ScreenCraft.stream.{}", mode_name(mode)?);
        entry(&service, name)?.set_password(raw.trim())?;
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    bail!("native credential storage unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validate_before_storing_and_publishing() {
        use StreamMode::*;
        for raw in [
            "srt://host",
            "srt://name@host:2",
            "srt://host:42?secret=value",
            "srt://host:3/path",
            "srt://host:0",
        ] {
            assert!(parse(Srt, raw).is_err());
        }
        assert!(parse(Srt, "srt://127.0.0.1:8888").is_ok());
        assert!(parse(Rtmps, "rtmp://example.org/live/key").is_err());
        assert!(parse(Rtmps, "rtmps://example.org/live/key?auth=abc").is_ok());
        assert!(parse(Rtmp, "rtmp://example.org/live/").is_err());
    }
}
