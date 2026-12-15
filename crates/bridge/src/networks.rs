use std::path::PathBuf;

/// A chat network the helper can reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Network {
    pub id: &'static str,
    pub name: &'static str,
    pub color: &'static str,
}

const fn n(id: &'static str, name: &'static str, color: &'static str) -> Network {
    Network { id, name, color }
}

pub const NETWORKS: &[Network] = &[
    n("whatsapp", "WhatsApp", "#25D366"),
    n("instagram", "Instagram", "#E1306C"),
    n("messenger", "Messenger", "#0084FF"),
    n("signal", "Signal", "#3A76F0"),
    n("discord", "Discord", "#5865F2"),
    n("telegram", "Telegram", "#2AABEE"),
    n("slack", "Slack", "#4A154B"),
    n("linkedin", "LinkedIn", "#0A66C2"),
    n("twitter", "X", "#1D1D1F"),
    n("gmessages", "Google Messages", "#1A73E8"),
    n("gvoice", "Google Voice", "#0F9D58"),
    n("bluesky", "Bluesky", "#0085FF"),
];

pub fn network(id: &str) -> Option<&'static Network> {
    NETWORKS.iter().find(|n| n.id == id)
}

/// Where the helper should be: `BIRDSONG_BRIDGE_BIN`, or beside this executable.
pub(crate) fn binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("BIRDSONG_BRIDGE_BIN").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join("birdsong-bridge"))
}

/// Whether the helper program is present, so that bridge accounts can work.
pub fn available() -> bool {
    use std::os::unix::fs::PermissionsExt;
    binary().and_then(|p| std::fs::metadata(p).ok()).is_some_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub(crate) fn missing(network: &Network) -> anyhow::Error {
    anyhow::anyhow!("This copy of Birdsong has no chat network helper, so it can't connect to {}. Install Birdsong again.", network.name)
}
