//! Where a sheet's link goes (`@betteroffice/xlsx` `hyperlinks`, `spreadsheet.tsx` `sheetLinkUrl`
//! and `links.ts` `externalUrl`), delegating normalization to `office_protocol`.

pub use betteroffice_xlsx::HyperlinkRegion;
pub use office_protocol::link_location;

/// Normalizes a worksheet hyperlink's external HTTP(S) or `mailto:` destination URL.
pub fn link_url(link: &HyperlinkRegion) -> Option<String> {
    office_protocol::link_url_parts(link.external_target.as_deref(), link.location.as_deref())
}
