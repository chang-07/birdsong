use birdsong_core::OutboxItem;

use crate::beeper::BeeperClient;

pub async fn dispatch(item: &OutboxItem, beeper: Option<&BeeperClient>) -> anyhow::Result<()> {
    if item.envelope.is_some() {
        anyhow::bail!("mail drafts are dispatched by the mail connector");
    }
    if item.network.as_deref() == Some("iMessage") {
        anyhow::bail!("iMessage drafts are dispatched by the iMessage connector");
    }
    let beeper = beeper.ok_or_else(|| anyhow::anyhow!("no Beeper token available to send this"))?;
    beeper.send(&item.conversation_external_id, &item.body, None).await?;
    Ok(())
}
