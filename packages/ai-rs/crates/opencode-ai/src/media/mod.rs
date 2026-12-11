//! Media modality request/response models and execution engines.
//!
//! Parallel modality PRs add one standalone file per modality and register a single
//! `#[cfg(feature = "...")] pub mod ...;` line here.

#[cfg(feature = "decision")]
pub mod decision;
#[cfg(feature = "embedding")]
pub mod embedding;
#[cfg(feature = "experimental")]
pub mod extraction;

#[cfg(any(feature = "embedding", feature = "decision", feature = "experimental"))]
pub(crate) async fn read_executed_body(
    mut stream: crate::transport::TimedBodyStream,
) -> crate::error::Result<bytes::Bytes> {
    use futures_util::StreamExt;
    let mut buf = Vec::new();
    while let Some(chunk) = stream.next().await {
        buf.extend_from_slice(&chunk?);
    }
    Ok(bytes::Bytes::from(buf))
}
