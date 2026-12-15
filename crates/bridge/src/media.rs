//! `bridge://<account id>/<media id>` addresses for attachments and avatars.

use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Semaphore;

use crate::gate::{data_dir, known};

const PLAIN: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
/// Pictures are asked for as soon as a chat is drawn, often before the network is up.
const CONNECT: Duration = Duration::from_secs(45);
/// A fresh inbox asks for hundreds of pictures at once; the helper gets a few at a time.
static SLOTS: Semaphore = Semaphore::const_new(6);
const DOWNLOAD: Duration = Duration::from_secs(10 * 60);

pub(crate) fn address(account_id: &str, media: &str) -> String {
    format!("bridge://{}/{}", utf8_percent_encode(account_id, PLAIN), utf8_percent_encode(media, PLAIN))
}

fn parse(url: &str) -> Option<(String, String)> {
    let (account, media) = url.strip_prefix("bridge://")?.split_once('/')?;
    let plain = |s: &str| percent_decode_str(s).decode_utf8().ok().map(|s| s.into_owned()).filter(|s| !s.is_empty());
    Some((plain(account)?, plain(media)?))
}

pub(crate) fn install() {
    birdsong_matrix::media::set_bridge(|url| Box::pin(open(url)) as Pin<Box<_>>);
}

async fn open(url: String) -> anyhow::Result<PathBuf> {
    #[derive(Deserialize)]
    struct Fetched {
        path: PathBuf,
    }
    let (account, media) = parse(&url).ok_or_else(|| anyhow::anyhow!("not a chat network attachment"))?;
    let root = data_dir(&account)?.join("media");
    let gate = known(&account).ok_or_else(|| anyhow::anyhow!("the attachment's account is not connected"))?;
    let client =
        gate.wait_client(CONNECT, true).await.ok_or_else(|| anyhow::anyhow!("the attachment's account is not connected"))?;
    let _slot = SLOTS.acquire().await?;
    let got: Fetched = client.request("fetch_media", json!({ "media": media }), Some(DOWNLOAD)).await?;
    let path = tokio::fs::canonicalize(root.join(got.path)).await?;
    let root = tokio::fs::canonicalize(&root).await?;
    anyhow::ensure!(path.starts_with(&root) && path.is_file(), "the helper pointed outside its media folder");
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::{address, parse};

    #[test]
    fn addresses_survive_any_id() {
        for (account, media) in [("whatsapp-1-555", "abc"), ("é t", "mxc://a/b?c=%20#é\n"), ("a", "../../config.json")] {
            let url = address(account, media);
            assert_eq!(url.matches('/').count(), 3, "{url}");
            assert_eq!(parse(&url), Some((account.to_string(), media.to_string())));
        }
        assert_eq!(address("wa", "a/b"), "bridge://wa/a%2Fb");
        for bad in ["", "bridge://", "bridge://a", "bridge://a/", "bridge:///b", "https://a/b"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
