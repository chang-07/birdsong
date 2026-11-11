use birdsong_core::OutboxItem;

use crate::beeper::BeeperClient;

pub const BLOCKED_NETWORKS: &[&str] = &["discord"];

pub fn blocked(network: Option<&str>) -> Option<String> {
    let n = network?.trim().to_lowercase();
    BLOCKED_NETWORKS.iter().any(|b| *b == n).then_some(n)
}

pub async fn dispatch(item: &OutboxItem, beeper: Option<&BeeperClient>) -> anyhow::Result<()> {
    if item.envelope.is_some() {
        anyhow::bail!("mail drafts are dispatched by the mail connector");
    }
    if item.network.as_deref() == Some("iMessage") {
        anyhow::bail!("iMessage drafts are dispatched by the iMessage connector");
    }
    if let Some(net) = blocked(item.network.as_deref()) {
        anyhow::bail!("sending on {net} is blocked by policy");
    }
    let beeper = beeper.ok_or_else(|| anyhow::anyhow!("no Beeper token available to send this"))?;
    beeper.send(&item.conversation_external_id, &item.body, None).await?;
    Ok(())
}
