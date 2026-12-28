//! The `ui.*` node vocabulary and each node's props, for decoding props tables by key.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

use crate::props::PackedProps;
use crate::{PropsSpec, string_enum};

string_enum! {
    /// A `ui.*` node constructor.
    pub enum NodeKind {
        /// A container with no direction of its own: children stack on top of each other.
        Box = "box",
        /// A horizontal stack.
        Row = "row",
        /// A vertical stack.
        Col = "col",
        /// A layout container whose border takes room in layout, snapped to device pixels at every display scale as a CSS `border-box` border does.
        Frame = "frame",
        /// Flexible space in a stack.
        Spacer = "spacer",
        /// A 1 px rule, laid out as a 1px CSS border is: one device pixel up to 1.5x, two at 2x. A box whose height counts its border holds it beside its content.
        Divider = "divider",
        /// Text. Values after the props fill `{1}`, `{2}`... in `content`, written straight into the text: `ui.text("{1} / {2}", VALUE, read, write)`. Other braces stay as they are.
        Text = "text",
        /// Inline rich text with styled spans, strikethroughs, and links (`onLink`).
        Rich = "rich",
        /// One of the app's icons.
        Icon = "icon",
        /// An image the host holds, or loads from `src`. While it loads its box shows the `placeholder`; `fallback` takes its place when it fails (a site's letter in place of its icon).
        Image = "image",
        /// A native video player bound to a `Video` handle or `src` (HTTP/HTTPS URL, server path, plugin file, or workspace file), with optional playback props, poster image, and native controls.
        Video = "video",
        /// Wraps children with a custom WGSL fragment shader (desktop, requires `shaders`) and/or a `ColorMatrix` filter (desktop and `wasm32`).
        Shader = "shader",
        /// A native GPU 2D vector canvas rendering declarative shapes (lines, polylines, polygons, rounded rects, circles/arcs, and SVG paths) with optional child overlay nodes and pointer/scroll callbacks.
        Canvas = "canvas",
        /// An interactive GPU framebuffer/media surface rendering an `Images` handle (including live `Images.UpdateRgba` streams) with normalized pointer, scroll, and keyboard input callbacks.
        Surface = "surface",
        /// A number shown as text. Hosts that can animate changed digits do.
        Metric = "metric",
        /// Text with the app's loading shimmer.
        Shimmer = "shimmer",
        /// A keyboard shortcut chip.
        Keybind = "keybind",
        /// The app's own button.
        Button = "button",
        /// The app's own icon button.
        IconButton = "iconButton",
        /// The app's own switch.
        Switch = "switch",
        /// Desktop's compact checkbox with its label.
        Checkbox = "checkbox",
        /// A radio row.
        Radio = "radio",
        /// The app's own text field.
        Field = "field",
        /// A listbox container (`role="listbox"`) of selectable `ui.option` rows.
        Listbox = "listbox",
        /// One selectable option row (`role="option"`) inside a `ui.listbox`.
        Option = "option",
        /// Desktop's select dropdown control.
        Select = "select",
        /// The app's segmented control.
        Segmented = "segmented",
        /// The app's spinner.
        Loader = "loader",
        /// The app's progress ring: a track and an arc from twelve o'clock, clockwise.
        ProgressCircle = "progressCircle",
        /// A themed linear progress track with optional 30 fps indeterminate sweep.
        ProgressBar = "progressBar",
        /// A pill or underline tab bar with labels, optional icons, and badges.
        Tabs = "tabs",
        /// An expandable disclosure section wrapping `rune_kit::Collapsible`.
        Collapsible = "collapsible",
        /// A range slider wrapping `rune_kit::Slider` with optional numeric readout.
        Slider = "slider",
        /// A structured data table with optional sticky header, sorting, and row selection.
        Table = "table",
        /// A controlled hierarchical tree view for custom outlines and structured items.
        Tree = "tree",
        /// A line, bar, or compact sparkline chart backed by `rune-kit`.
        Chart = "chart",
        /// A server's health indicator, for a server source's row.
        ServerIndicator = "serverIndicator",
        /// A status capsule.
        Pill = "pill",
        /// Desktop's compact badge.
        Badge = "badge",
        /// A settings row: title and description beside a control.
        SettingsRow = "settingsRow",
        /// A card of settings rows.
        SettingsList = "settingsList",
        /// A popover row that opens a nested popover.
        FlyoutRow = "flyoutRow",
        /// The app's dialog header: title, description and close button. Its close button closes this plugin's dialog, as Esc does.
        DialogHeader = "dialogHeader",
        /// Wraps `children[0]` (trigger) and shows rich `UiNode` `children[1]` in a floating tooltip surface while hovered or while `open` is true.
        Tooltip = "tooltip",
        /// Wraps children as a draggable item matched to `ui.dropZone` targets in the same `group`.
        DragItem = "dragItem",
        /// Drop target accepting items from `ui.dragItem` sources in the same `group`, with before/inside/after placement.
        DropZone = "dropZone",
        /// Two panes separated by a pointer- and keyboard-resizable divider.
        SplitPane = "splitPane",
        /// An inline syntax-highlighted code snippet without requiring a workspace file.
        Code = "code",
        /// Markdown, as the timeline draws a reply.
        Markdown = "markdown",
        /// A long list that builds only its visible rows.
        VirtualList = "virtualList",
        /// A terminal.
        TerminalSurface = "terminalSurface",
        /// A terminal tab's label: its prompt glyph and title, at most 160 wide.
        TerminalTabLabel = "terminalTabLabel",
        /// A web page.
        BrowserSurface = "browserSurface",
        /// A highlighted file.
        CodeView = "codeView",
        /// Changes, split or unified.
        DiffView = "diffView",
        /// A folder's file tree.
        FileTree = "fileTree",
        /// A resizable sidebar at a panel's start or end, its children stacked in it.
        PanelSidebar = "panelSidebar",
        /// The app's Open in split button for a path.
        OpenInButton = "openInButton",
        /// A Word document's pages or a deck's slides, fit to the pane's width, with zoom controls.
        OfficePages = "officePages",
        /// A workbook's sheet: its headers and the cells under the scroll position.
        OfficeSheet = "officeSheet",
        /// An interactive UI outline, from a ```` ```ui ```` code block.
        GenUi = "genUi",
        /// An isolated embedded web surface created by `Embeds.CreateAsync`, usable in panels, dialogs, slots and auxiliary windows.
        Embed = "embed",
        /// A GPU vector performance chart painted directly from the current window's published snapshot without JS RGBA buffers or image atlas uploads.
        PerfChart = "perfChart",
    }
}

string_enum! {
    /// What a node is for.
    pub enum NodeCategory {
        /// `layout` nodes.
        Layout = "layout",
        /// `content` nodes.
        Content = "content",
        /// `control` nodes.
        Control = "control",
        /// `native` nodes.
        Native = "native",
    }
}

impl NodeKind {
    pub fn category(self) -> NodeCategory {
        match self {
            Self::Box | Self::Row | Self::Col | Self::Frame | Self::Spacer | Self::Divider | Self::Listbox | Self::Option | Self::SplitPane => NodeCategory::Layout,
            Self::Text | Self::Rich | Self::Icon | Self::Image | Self::Video | Self::Shader | Self::Canvas | Self::Surface | Self::Metric | Self::Shimmer | Self::Keybind | Self::ProgressCircle | Self::ProgressBar | Self::Table | Self::Tree | Self::Chart => NodeCategory::Content,
            Self::Button | Self::IconButton | Self::Switch | Self::Checkbox | Self::Radio | Self::Field | Self::Select | Self::Segmented | Self::Loader | Self::Tabs | Self::Collapsible | Self::Slider | Self::ServerIndicator | Self::Pill | Self::Badge | Self::SettingsRow | Self::SettingsList | Self::FlyoutRow | Self::DialogHeader | Self::Tooltip | Self::DragItem | Self::DropZone => NodeCategory::Control,
            Self::Code | Self::Markdown | Self::VirtualList | Self::TerminalSurface | Self::TerminalTabLabel | Self::BrowserSurface | Self::CodeView | Self::DiffView | Self::FileTree | Self::PanelSidebar | Self::OpenInButton | Self::OfficePages | Self::OfficeSheet | Self::GenUi | Self::Embed | Self::PerfChart => NodeCategory::Native,
        }
    }

    /// The host renders it with a native engine.
    pub fn is_native(self) -> bool {
        self.category() == NodeCategory::Native
    }

    /// Its props, by key.
    pub fn props(self) -> &'static PropsSpec {
        match self {
            Self::Box | Self::Row | Self::Col => &UI_BOX_PROPS,
            Self::Frame => &UI_FRAME_PROPS,
            Self::Spacer => &UI_SPACER_PROPS,
            Self::Divider => &UI_DIVIDER_PROPS,
            Self::Text | Self::Rich | Self::Shimmer => &UI_TEXT_PROPS,
            Self::Icon => &UI_ICON_PROPS,
            Self::Image => &UI_IMAGE_PROPS,
            Self::Video => &UI_VIDEO_PROPS,
            Self::Shader => &UI_SHADER_PROPS,
            Self::Canvas => &UI_CANVAS_PROPS,
            Self::Surface => &UI_SURFACE_PROPS,
            Self::Metric => &UI_METRIC_PROPS,
            Self::Keybind => &UI_KEYBIND_PROPS,
            Self::Button => &UI_BUTTON_PROPS,
            Self::IconButton => &UI_ICON_BUTTON_PROPS,
            Self::Switch => &UI_SWITCH_PROPS,
            Self::Checkbox => &UI_CHECKBOX_PROPS,
            Self::Radio => &UI_RADIO_PROPS,
            Self::Field => &UI_FIELD_PROPS,
            Self::Listbox => &UI_LISTBOX_PROPS,
            Self::Option => &UI_OPTION_PROPS,
            Self::Select => &UI_SELECT_PROPS,
            Self::Segmented => &UI_SEGMENTED_PROPS,
            Self::Loader => &UI_LOADER_PROPS,
            Self::ProgressCircle => &UI_PROGRESS_CIRCLE_PROPS,
            Self::ProgressBar => &UI_PROGRESS_BAR_PROPS,
            Self::Tabs => &UI_TABS_PROPS,
            Self::Collapsible => &UI_COLLAPSIBLE_PROPS,
            Self::Slider => &UI_SLIDER_PROPS,
            Self::Table => &UI_TABLE_PROPS,
            Self::Tree => &UI_TREE_PROPS,
            Self::Chart => &UI_CHART_PROPS,
            Self::ServerIndicator => &UI_SERVER_INDICATOR_PROPS,
            Self::Pill => &UI_PILL_PROPS,
            Self::Badge => &UI_BADGE_PROPS,
            Self::SettingsRow => &UI_SETTINGS_ROW_PROPS,
            Self::SettingsList => &UI_SETTINGS_LIST_PROPS,
            Self::FlyoutRow => &UI_FLYOUT_ROW_PROPS,
            Self::DialogHeader => &UI_DIALOG_HEADER_PROPS,
            Self::Tooltip => &UI_TOOLTIP_PROPS,
            Self::DragItem => &UI_DRAG_ITEM_PROPS,
            Self::DropZone => &UI_DROP_ZONE_PROPS,
            Self::SplitPane => &UI_SPLIT_PANE_PROPS,
            Self::Code => &UI_CODE_PROPS,
            Self::Markdown => &UI_MARKDOWN_PROPS,
            Self::VirtualList => &UI_VIRTUAL_LIST_PROPS,
            Self::TerminalSurface => &UI_TERMINAL_SURFACE_PROPS,
            Self::TerminalTabLabel => &UI_TERMINAL_TAB_LABEL_PROPS,
            Self::BrowserSurface => &UI_BROWSER_SURFACE_PROPS,
            Self::CodeView => &UI_CODE_VIEW_PROPS,
            Self::DiffView => &UI_DIFF_VIEW_PROPS,
            Self::FileTree => &UI_FILE_TREE_PROPS,
            Self::PanelSidebar => &UI_PANEL_SIDEBAR_PROPS,
            Self::OpenInButton => &UI_OPEN_IN_BUTTON_PROPS,
            Self::OfficePages => &UI_OFFICE_PAGES_PROPS,
            Self::OfficeSheet => &UI_OFFICE_SHEET_PROPS,
            Self::GenUi => &UI_GEN_UI_PROPS,
            Self::Embed => &UI_EMBED_PROPS,
            Self::PerfChart => &UI_PERF_CHART_PROPS,
        }
    }
}

static PACKED_PROPS: PackedProps = PackedProps {
    pool: "UiBadgePropstextvarianticonmonostandardhighContrastUiBoxPropsgapalignUiAlignjustifyUiJustifycenterwrapcolsaspectfillgradientColorangleradialcxcyhoverpressselectedborderborderWidthoutlineoutlineWidthradiuscornersnumbershadowElevationraiseclipscrollYscrollXstickBottomdragAxisfocusabledisabledonPressmenuTriggeronMiddlePressonHoveronScrollonDragonLinkhoverTransitionhoverGrouphoverGroupColorrevealOnHoverscalerotateoriginUiPointoffsetpressScalepressOffsetbounceloopenterexitlayoutmatchedmatchedCropcolorUiBrowserSurfacePropsareaWidthareaHeighttabBrowserTabfocusedUiButtonPropsButtonVariantsizeControlSizeloadingpressedautofocusfocusReturnUiCanvasPropsviewBoxshapesCanvasOpcrisponPointerDownonPointerMoveonPointerUpUiChartPropskindlabelsstringseriesUiChartSeriesrangehorizontalhoveredIndexheightUiCheckboxPropsdescriptioncheckedindeterminatesurfacepresentationonChangeUiCodePropscontentlanguagelineNumbersmaxLinesUiCodeViewPropsdocCodeDocumentlineWrapshowLineNumbersrevealLineUiCollapsiblePropstitleopenbadgearrowghostonToggleUiDialogHeaderPropshideClosecloseLabelwrapTitleUiDiffViewPropsdiffDiffDocumentmodeDiffModeexpandfilelistUiDividerPropsverticalUiDragItemPropsgroupdatalabelonDragStartonDragEndUiDropZonePropsonDragOveronDropUiEmbedPropsembedUiFieldPropseditorEditorplaceholderinvalidsecurereadOnlymultilineFieldVariantclearablefocusDownkeysonSubmitonPasteUiFileTreePropstreeFileTreeModelallowedkindsfilterselectedPathhighlightedPathonSelectonContextMenunarrowwidthUiFlyoutRowPropsdetailpopoverpropsalertsideSideUiFramePropsdirectionUiDirectionborderSidesfocusGrouponKeystickyToponFileDropUiGenUiPropssourcestreamingUiIconButtonPropsexpandedkeybindUiIconPropstoneTonespinessentialUiImagePropsimageImageIdsrcfitImageFitfadeInpreviewUiKeybindPropscommandUiLayoutPropskeywhminWminHmaxWmaxHgrowshrinkpadpxpyptprpbplmmxmymtmrmbmlpinUiPinopacityroleRolehelphelpSidehelpOpendircursorUiListboxPropsUiLoaderPropsUiMarkdownPropscomponentsMarkdownComponentslineHeighthighlightsstring | MarkdownHighlightselectableUiMetricPropsvaluetabularanimateweightFontWeighttrackingUiOfficePagesPropsdocumentOfficeDocumentOfficePagesLabelsUiOfficeSheetPropsOfficeSheetLabelsUiOpenInButtonPropspathUiOptionPropsUiPanelSidebarPropsidminWidthmaxWidthlockedUiPerfChartPropsPerfChartKindstageModeceilMsstrokeWidthculpritKeyUiPillPropsUiProgressBarPropsmaxUiProgressCirclePropspercentageappearanceProgressAppearancetrackoverlayprogressUiRadioPropsUiSegmentedPropsitemsUiSegmentedItemshowLabelsUiSelectPropsoptionsUiSelectOptionUiServerIndicatorPropshealthServerHealthauthconnectingUiSettingsListPropscatalogUiSettingsRowPropsUiShaderPropsshaderuniformsuniformIdtextures(ImageId | string | ShaderTextureRef)clockpendingShaderPendingColorFilterSpecUiSliderPropsminstepshowValueUiSpacerPropsUiSplitPanePropsSplitDirectionminSizemaxSizeonResizeUiSurfacePropsonKeyDownonKeyUpcaptureKeysUiSwitchPropsUiTablePropscolumnsUiTableColumnrows{ [string]: any }rowKeysortKeysortDirselectedKeystickyHeaderstripedcompactonSortonRowPressUiTabsPropsUiTabItemUiTerminalSurfacePropssessionPtySessionfontFamilyfontSizesessionIdUiTerminalTabLabelPropsUiTextPropsnoWraptruncatefadeOuttextAlignAlignUiTooltipPropsUiTreePropsTreeNodeSpecselectedIdexpandedIdsindentUiVideoPropsvideoVideoIdplayingmutedvolumecontrolsposterUiVirtualListPropscountestimatedRowHeightversionrowVersionsMemoVersionrenderRowonVisibleRowsscrollToIndex",
    prop_name_off: &[
        12, 16, 23, 27, 31, 39, 61, 64, 76, 92, 98, 102, 106, 112, 116, 129, 134, 140, 142, 144,
        149, 154, 162, 168, 179, 186, 198, 204, 217, 232, 237, 241, 248, 255, 266, 274, 283, 291, 298, 309,
        322, 329, 337, 343, 349, 364, 374, 389, 402, 407, 413, 426, 432, 442, 453, 459, 463, 468, 472, 478,
        485, 496, 522, 531, 541, 554, 12, 23, 16, 587, 283, 602, 609, 291, 298, 616, 625, 649, 656, 670,
        675, 688, 701, 329, 724, 728, 740, 759, 764, 774, 786, 322, 12, 807, 818, 825, 838, 845, 283, 857,
        876, 883, 98, 891, 902, 925, 940, 948, 963, 991, 996, 23, 1000, 1005, 1010, 587, 1015, 991, 807, 1000,
        1042, 1051, 1061, 1085, 1101, 1113, 1119, 963, 1123, 1141, 496, 1164, 1169, 1173, 283, 1178, 1189, 1164, 283, 1213,
        1223, 1241, 198, 1173, 1258, 1270, 587, 1281, 1288, 283, 1294, 1302, 27, 891, 16, 23, 1323, 1332, 1341, 1345,
        1353, 1375, 1392, 1399, 1404, 1410, 1422, 1437, 1445, 1458, 1464, 12, 23, 1485, 1491, 1498, 1503, 1508, 198, 1528,
        1548, 625, 1559, 1341, 1569, 1445, 1574, 1583, 1605, 1611, 23, 16, 587, 283, 609, 1637, 496, 1645, 291, 298,
        616, 625, 587, 496, 1663, 374, 389, 1671, 1675, 1696, 1708, 1711, 198, 1270, 1722, 1728, 1749, 1341, 1769, 1772,
        1773, 1774, 1778, 1782, 1786, 1790, 1794, 1800, 1803, 1805, 1807, 1809, 1811, 1813, 1815, 1816, 1818, 1820, 1822, 1824,
        1826, 1828, 1836, 1843, 1173, 1851, 1855, 1863, 1871, 1874, 587, 1605, 1922, 587, 1950, 1960, 1996, 1611, 343, 2019,
        12, 2024, 2031, 587, 2038, 1950, 2054, 496, 2080, 728, 2080, 728, 2173, 154, 2209, 1464, 2211, 2219, 2227, 724,
        2262, 2271, 2277, 2288, 12, 23, 1663, 609, 291, 2019, 2327, 1663, 786, 825, 1173, 2351, 2361, 587, 2277, 2389,
        2394, 2401, 12, 807, 818, 1663, 1950, 283, 857, 2437, 2019, 857, 2457, 2019, 1270, 2480, 283, 857, 2523, 2541,
        2545, 991, 2574, 2209, 991, 807, 2612, 2618, 2626, 2635, 2680, 2685, 1404, 2019, 2733, 2327, 2736, 1173, 2740, 283,
        587, 857, 1871, 587, 2792, 2799, 2806, 1696, 1708, 1711, 198, 1270, 274, 675, 688, 701, 329, 2828, 2837, 2844,
        818, 283, 857, 2880, 2900, 2921, 2927, 2934, 2941, 2952, 2964, 2971, 2978, 2984, 2437, 2019, 16, 587, 857, 3036,
        3053, 3063, 554, 1464, 786, 1458, 3071, 3036, 991, 154, 587, 2038, 1950, 2054, 496, 27, 2024, 98, 3114, 3120,
        3128, 1996, 3135, 902, 343, 374, 389, 1508, 64, 61, 996, 283, 2437, 3186, 3196, 3207, 1437, 1015, 3225, 1708,
        3237, 3244, 459, 3249, 1711, 198, 3255, 3263, 3287, 3292, 3310, 3317, 241, 3339, 2921, 61, 3348, 329, 3361,
    ],
    prop_name_len: &[
        4, 7, 4, 4, 8, 12, 3, 5, 7, 6, 4, 4, 6, 4, 8, 5, 6, 2, 2, 5,
        5, 8, 6, 11, 7, 12, 6, 7, 6, 5, 4, 7, 7, 11, 8, 9, 8, 7, 11, 13,
        7, 8, 6, 6, 15, 10, 15, 13, 5, 6, 6, 6, 10, 11, 6, 4, 5, 4, 6, 7,
        11, 5, 9, 10, 3, 7, 4, 4, 7, 4, 8, 7, 7, 7, 11, 9, 11, 7, 6, 5,
        13, 13, 11, 8, 4, 6, 6, 5, 10, 12, 6, 7, 4, 11, 7, 13, 7, 12, 8, 8,
        7, 8, 4, 11, 8, 3, 8, 15, 10, 5, 4, 4, 5, 5, 5, 4, 8, 5, 11, 5,
        9, 10, 9, 4, 4, 6, 4, 10, 4, 8, 5, 5, 4, 5, 8, 11, 9, 5, 8, 10,
        6, 5, 6, 5, 6, 11, 4, 7, 6, 8, 8, 9, 4, 11, 7, 4, 9, 9, 4, 8,
        7, 4, 7, 5, 6, 12, 15, 8, 13, 6, 5, 4, 4, 6, 7, 5, 5, 4, 6, 9,
        11, 11, 10, 4, 5, 13, 9, 10, 6, 9, 4, 7, 4, 8, 7, 8, 5, 7, 7, 11,
        9, 11, 4, 5, 4, 15, 13, 4, 9, 5, 3, 3, 6, 11, 6, 7, 7, 4, 3, 1,
        1, 4, 4, 4, 4, 4, 6, 3, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2,
        2, 3, 7, 4, 5, 4, 8, 8, 3, 6, 4, 6, 10, 4, 10, 10, 10, 9, 6, 5,
        4, 7, 7, 4, 6, 10, 8, 5, 8, 6, 8, 6, 4, 8, 2, 5, 8, 8, 6, 4,
        9, 6, 11, 10, 4, 4, 4, 7, 7, 5, 3, 4, 6, 13, 5, 10, 10, 4, 11, 5,
        7, 8, 4, 11, 7, 4, 10, 8, 8, 5, 5, 8, 10, 5, 11, 7, 8, 8, 6, 4,
        10, 5, 7, 2, 5, 11, 6, 8, 9, 8, 5, 7, 6, 5, 3, 3, 4, 5, 9, 8,
        4, 8, 3, 4, 7, 7, 8, 5, 3, 3, 6, 11, 9, 13, 13, 11, 8, 9, 7, 11,
        7, 8, 8, 7, 4, 6, 7, 7, 11, 12, 7, 7, 6, 10, 5, 5, 7, 4, 8, 7,
        10, 8, 7, 5, 6, 6, 9, 7, 5, 8, 4, 6, 10, 8, 5, 4, 7, 4, 6, 8,
        7, 10, 9, 8, 6, 15, 13, 4, 5, 3, 4, 8, 5, 10, 11, 6, 8, 8, 5, 3,
        7, 5, 4, 6, 3, 6, 8, 6, 5, 18, 7, 11, 7, 9, 6, 3, 13, 8, 13,
    ],
    prop_tag_req: &[
        130, 16, 2, 3, 3, 3, 0, 7, 7, 3, 3, 1, 0, 4, 14, 0, 0, 0, 0, 4,
        4, 3, 4, 0, 4, 0, 0, 14, 7, 3, 16, 3, 3, 3, 16, 3, 3, 8, 3, 8,
        8, 8, 8, 8, 16, 3, 4, 3, 0, 0, 13, 13, 0, 13, 16, 2, 2, 2, 3, 2,
        3, 4, 0, 0, 140, 3, 2, 2, 7, 7, 3, 3, 3, 8, 3, 3, 2, 14, 14, 3,
        8, 8, 8, 8, 144, 14, 142, 14, 3, 1, 0, 8, 130, 2, 131, 3, 16, 3, 3, 8,
        130, 2, 3, 3, 1, 140, 3, 3, 1, 130, 131, 2, 2, 16, 3, 16, 8, 130, 2, 2,
        3, 2, 3, 140, 135, 3, 2, 1, 3, 3, 4, 130, 130, 2, 3, 8, 8, 130, 3, 8,
        8, 130, 0, 2, 140, 2, 7, 3, 3, 3, 3, 3, 3, 3, 7, 2, 3, 2, 14, 8,
        8, 140, 14, 15, 2, 2, 2, 8, 8, 3, 0, 130, 2, 2, 130, 15, 3, 7, 0, 7,
        14, 2, 3, 14, 8, 8, 0, 8, 130, 3, 130, 7, 7, 3, 3, 3, 4, 2, 8, 3,
        3, 2, 0, 4, 7, 4, 3, 3, 3, 12, 2, 7, 0, 4, 3, 3, 2, 2, 2, 5,
        5, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 13, 0, 7, 2, 2, 7, 3, 16, 16, 0, 130, 13, 16, 0, 14, 3, 3, 8, 128,
        130, 3, 3, 0, 7, 0, 0, 4, 141, 141, 141, 13, 130, 3, 130, 0, 0, 0, 3, 135,
        16, 0, 0, 2, 130, 2, 7, 3, 8, 0, 0, 16, 0, 3, 2, 128, 7, 0, 0, 4,
        4, 4, 130, 2, 131, 7, 0, 3, 8, 142, 130, 8, 3, 2, 2, 142, 3, 8, 13, 3,
        3, 2, 3, 130, 130, 2, 2, 14, 2, 14, 3, 7, 13, 128, 0, 0, 0, 2, 3, 3,
        16, 8, 7, 0, 0, 0, 8, 12, 2, 7, 0, 4, 3, 16, 16, 16, 16, 16, 16, 3,
        131, 3, 8, 142, 142, 2, 2, 16, 2, 3, 3, 3, 8, 8, 142, 130, 16, 16, 8, 12,
        2, 0, 3, 0, 0, 3, 2, 140, 130, 3, 0, 7, 0, 0, 4, 3, 3, 3, 3, 3,
        3, 3, 7, 1, 8, 4, 3, 7, 7, 0, 3, 3, 142, 2, 14, 0, 8, 8, 12, 2,
        3, 3, 3, 0, 7, 0, 3, 2, 129, 128, 134, 14, 3, 137, 9, 0, 8, 8, 1,
    ],
    prop_ty_idx: &[
        255, 255, 255, 255, 255, 255, 255, 0, 1, 255, 255, 255, 255, 255, 2, 255, 255, 255, 255, 255,
        255, 255, 255, 255, 255, 255, 255, 3, 4, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
        255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 5, 5, 255, 5, 255, 255, 255, 255, 255, 255,
        255, 255, 255, 255, 6, 255, 255, 255, 7, 8, 255, 255, 255, 255, 255, 255, 255, 3, 9, 255,
        255, 255, 255, 255, 255, 10, 11, 3, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
        255, 255, 255, 255, 255, 12, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
        255, 255, 255, 13, 14, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
        255, 255, 255, 255, 15, 255, 8, 255, 255, 255, 255, 255, 255, 255, 16, 255, 255, 255, 10, 255,
        255, 17, 10, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 18, 255, 19,
        3, 255, 255, 10, 255, 255, 255, 255, 255, 255, 255, 7, 8, 255, 255, 255, 255, 255, 255, 255,
        255, 255, 255, 255, 20, 255, 255, 255, 255, 21, 255, 22, 255, 255, 255, 255, 255, 255, 255, 255,
        255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
        255, 23, 255, 24, 255, 255, 18, 255, 255, 255, 255, 255, 25, 255, 255, 26, 255, 255, 255, 255,
        255, 255, 255, 255, 27, 255, 255, 255, 28, 29, 28, 30, 255, 255, 255, 255, 255, 255, 255, 31,
        255, 255, 255, 255, 255, 255, 20, 255, 255, 255, 255, 255, 255, 255, 255, 255, 32, 255, 255, 255,
        255, 255, 255, 255, 255, 20, 255, 255, 255, 33, 255, 255, 255, 255, 255, 34, 255, 255, 35, 255,
        255, 255, 255, 255, 255, 255, 255, 3, 255, 36, 255, 37, 38, 255, 255, 255, 255, 255, 255, 255,
        255, 255, 39, 255, 255, 255, 255, 21, 255, 22, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
        255, 255, 255, 40, 41, 255, 255, 255, 255, 255, 255, 255, 255, 255, 42, 255, 255, 255, 255, 43,
        255, 255, 255, 255, 255, 255, 255, 43, 255, 255, 255, 27, 255, 255, 255, 255, 255, 255, 255, 255,
        255, 255, 44, 255, 255, 255, 255, 18, 44, 255, 255, 255, 45, 255, 10, 255, 255, 255, 46, 255,
        255, 255, 255, 255, 22, 255, 255, 255, 255, 255, 255, 47, 255, 255, 255, 255, 255, 255, 255,
    ],
    ty_off: &[
        69, 83, 124, 211, 223, 419, 544, 574, 591, 662, 734, 746, 928, 1089, 1105, 1264, 1311, 1379, 1512, 1537,
        1667, 1701, 1714, 1831, 1847, 1932, 1970, 2044, 2088, 2102, 2137, 2249, 2371, 2442, 2487, 2529, 2643, 2692, 2705, 2778,
        2887, 2904, 3005, 3043, 3144, 3174, 3230, 3328,
    ],
    ty_len: &[
        7, 9, 5, 6, 9, 7, 10, 13, 11, 8, 6, 13, 12, 12, 8, 6, 12, 13, 4, 11,
        4, 7, 8, 5, 4, 18, 26, 10, 14, 17, 17, 13, 18, 15, 14, 12, 37, 13, 15, 14,
        13, 17, 9, 10, 5, 12, 7, 11,
    ],
    spec_name_off: &[
        0, 51, 501, 561, 636, 712, 792, 865, 910, 973, 1023, 1070, 1127, 1149, 1198, 1229, 1246, 1360, 1469, 1516,
        1593, 1620, 1652, 1684, 1735, 1756, 1880, 1894, 1907, 2006, 2062, 2119, 2154, 2177, 2190, 2233, 2298, 2309, 2330, 2409,
        2421, 2467, 2501, 2555, 2581, 2599, 2720, 2749, 2762, 2814, 2855, 2868, 2994, 3014, 3080, 3103, 3149, 3163, 3213, 3269,
    ],
    spec_name_len: &[
        12, 10, 21, 13, 13, 12, 15, 11, 15, 18, 19, 15, 14, 15, 15, 12, 12, 15, 16, 12,
        12, 17, 11, 12, 14, 13, 14, 13, 15, 13, 18, 18, 19, 13, 19, 16, 11, 18, 21, 12,
        16, 13, 22, 19, 18, 13, 13, 13, 16, 14, 13, 12, 11, 22, 23, 11, 14, 11, 12, 18,
    ],
    spec_base: &[
        25, 25, 25, 25, 1, 25, 25, 25, 25, 25, 25, 25, 25, 25, 25, 25, 25, 25, 25, 1,
        25, 25, 25, 25, 25, 255, 19, 25, 25, 25, 25, 25, 25, 19, 25, 25, 25, 25, 25, 25,
        25, 25, 25, 25, 25, 1, 25, 25, 25, 25, 25, 25, 25, 25, 25, 25, 25, 25, 25, 25,
    ],
    spec_start: &[
        0, 6, 62, 66, 77, 84, 92, 100, 105, 109, 117, 123, 129, 131, 137, 141, 144, 161, 171, 179,
        188, 190, 202, 209, 216, 218, 250, 250, 251, 259, 268, 270, 272, 273, 274, 279, 284, 289, 295, 302,
        309, 313, 318, 321, 323, 326, 333, 342, 342, 347, 360, 363, 374, 379, 387, 390, 407, 412, 418, 428,
        439,
    ],
    unpacked: std::sync::OnceLock::new(),
};

/// `UiBadgeProps`.
pub static UI_BADGE_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 0);

/// `UiBoxProps`.
pub static UI_BOX_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 1);

/// `UiBrowserSurfaceProps`.
pub static UI_BROWSER_SURFACE_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 2);

/// `UiButtonProps`.
pub static UI_BUTTON_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 3);

/// `UiCanvasProps`.
pub static UI_CANVAS_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 4);

/// `UiChartProps`.
pub static UI_CHART_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 5);

/// `UiCheckboxProps`.
pub static UI_CHECKBOX_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 6);

/// `UiCodeProps`.
pub static UI_CODE_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 7);

/// `UiCodeViewProps`.
pub static UI_CODE_VIEW_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 8);

/// `UiCollapsibleProps`.
pub static UI_COLLAPSIBLE_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 9);

/// `UiDialogHeaderProps`.
pub static UI_DIALOG_HEADER_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 10);

/// `UiDiffViewProps`.
pub static UI_DIFF_VIEW_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 11);

/// `UiDividerProps`.
pub static UI_DIVIDER_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 12);

/// `UiDragItemProps`.
pub static UI_DRAG_ITEM_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 13);

/// `UiDropZoneProps`.
pub static UI_DROP_ZONE_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 14);

/// `UiEmbedProps`.
pub static UI_EMBED_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 15);

/// `UiFieldProps`.
pub static UI_FIELD_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 16);

/// `UiFileTreeProps`.
pub static UI_FILE_TREE_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 17);

/// `UiFlyoutRowProps`.
pub static UI_FLYOUT_ROW_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 18);

/// `UiFrameProps`.
pub static UI_FRAME_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 19);

/// `UiGenUiProps`.
pub static UI_GEN_UI_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 20);

/// `UiIconButtonProps`.
pub static UI_ICON_BUTTON_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 21);

/// `UiIconProps`.
pub static UI_ICON_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 22);

/// `UiImageProps`.
pub static UI_IMAGE_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 23);

/// `UiKeybindProps`.
pub static UI_KEYBIND_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 24);

/// `UiLayoutProps`.
pub static UI_LAYOUT_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 25);

/// `UiListboxProps`.
pub static UI_LISTBOX_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 26);

/// `UiLoaderProps`.
pub static UI_LOADER_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 27);

/// `UiMarkdownProps`.
pub static UI_MARKDOWN_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 28);

/// `UiMetricProps`.
pub static UI_METRIC_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 29);

/// `UiOfficePagesProps`.
pub static UI_OFFICE_PAGES_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 30);

/// `UiOfficeSheetProps`.
pub static UI_OFFICE_SHEET_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 31);

/// `UiOpenInButtonProps`.
pub static UI_OPEN_IN_BUTTON_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 32);

/// `UiOptionProps`.
pub static UI_OPTION_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 33);

/// `UiPanelSidebarProps`.
pub static UI_PANEL_SIDEBAR_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 34);

/// `UiPerfChartProps`.
pub static UI_PERF_CHART_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 35);

/// `UiPillProps`.
pub static UI_PILL_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 36);

/// `UiProgressBarProps`.
pub static UI_PROGRESS_BAR_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 37);

/// `UiProgressCircleProps`.
pub static UI_PROGRESS_CIRCLE_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 38);

/// `UiRadioProps`.
pub static UI_RADIO_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 39);

/// `UiSegmentedProps`.
pub static UI_SEGMENTED_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 40);

/// `UiSelectProps`.
pub static UI_SELECT_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 41);

/// `UiServerIndicatorProps`.
pub static UI_SERVER_INDICATOR_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 42);

/// `UiSettingsListProps`.
pub static UI_SETTINGS_LIST_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 43);

/// `UiSettingsRowProps`.
pub static UI_SETTINGS_ROW_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 44);

/// `UiShaderProps`.
pub static UI_SHADER_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 45);

/// `UiSliderProps`.
pub static UI_SLIDER_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 46);

/// `UiSpacerProps`.
pub static UI_SPACER_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 47);

/// `UiSplitPaneProps`.
pub static UI_SPLIT_PANE_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 48);

/// `UiSurfaceProps`.
pub static UI_SURFACE_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 49);

/// `UiSwitchProps`.
pub static UI_SWITCH_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 50);

/// `UiTableProps`.
pub static UI_TABLE_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 51);

/// `UiTabsProps`.
pub static UI_TABS_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 52);

/// `UiTerminalSurfaceProps`.
pub static UI_TERMINAL_SURFACE_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 53);

/// `UiTerminalTabLabelProps`.
pub static UI_TERMINAL_TAB_LABEL_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 54);

/// `UiTextProps`.
pub static UI_TEXT_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 55);

/// `UiTooltipProps`.
pub static UI_TOOLTIP_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 56);

/// `UiTreeProps`.
pub static UI_TREE_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 57);

/// `UiVideoProps`.
pub static UI_VIDEO_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 58);

/// `UiVirtualListProps`.
pub static UI_VIRTUAL_LIST_PROPS: PropsSpec = PropsSpec::packed(&PACKED_PROPS, 59);
