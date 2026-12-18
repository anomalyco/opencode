// Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.
// The host provides `@opencode/ui`; this file gives TypeScript and VS Code its types.
// Contract types are ambient globals (see ../opencode.d.ts).

declare namespace ui {
    type Token = SemanticToken;
    type Color = SemanticToken | HexColor;
    type Size = UiSize;
    type Node = UiNode;
    type Handler = UiHandler;
    type Event = UiEvent;
    type LayoutProps = UiLayoutProps;
    type Pin = UiPin;
    type Point = UiPoint;
    type RichSegment = UiRichSegment;
    type RichItem = UiRichItem;
    type BoxProps = UiBoxProps;
    type FrameProps = UiFrameProps;
    type TextProps = UiTextProps;
    type SpacerProps = UiSpacerProps;
    type DividerProps = UiDividerProps;
    type IconProps = UiIconProps;
    type ImageProps = UiImageProps;
    type VideoProps = UiVideoProps;
    type CanvasProps = UiCanvasProps;
    type SurfaceProps = UiSurfaceProps;
    type MetricProps = UiMetricProps;
    type ButtonProps = UiButtonProps;
    type IconButtonProps = UiIconButtonProps;
    type SwitchProps = UiSwitchProps;
    type CheckboxProps = UiCheckboxProps;
    type RadioProps = UiRadioProps;
    type FieldProps = UiFieldProps;
    type SegmentedItem = UiSegmentedItem;
    type ListboxProps = UiListboxProps;
    type OptionProps = UiOptionProps;
    type SelectOption = UiSelectOption;
    type SelectProps = UiSelectProps;
    type SegmentedProps = UiSegmentedProps;
    type LoaderProps = UiLoaderProps;
    type ServerIndicatorProps = UiServerIndicatorProps;
    type PillProps = UiPillProps;
    type KeybindProps = UiKeybindProps;
    type SettingsRowProps = UiSettingsRowProps;
    type SettingsListProps = UiSettingsListProps;
    type FlyoutRowProps = UiFlyoutRowProps;
    type BadgeProps = UiBadgeProps;
    type DialogHeaderProps = UiDialogHeaderProps;
    type TooltipProps = UiTooltipProps;
    type DragItemProps = UiDragItemProps;
    type DropZoneProps = UiDropZoneProps;
    type SplitPaneProps = UiSplitPaneProps;
    type CodeProps = UiCodeProps;
    type MarkdownProps = UiMarkdownProps;
    type VirtualListProps = UiVirtualListProps;
    type TerminalSurfaceProps = UiTerminalSurfaceProps;
    type TerminalTabLabelProps = UiTerminalTabLabelProps;
    type BrowserSurfaceProps = UiBrowserSurfaceProps;
    type CodeViewProps = UiCodeViewProps;
    type DiffViewProps = UiDiffViewProps;
    type FileTreeProps = UiFileTreeProps;
    type PanelSidebarProps = UiPanelSidebarProps;
    type OpenInButtonProps = UiOpenInButtonProps;
    type OfficePagesProps = UiOfficePagesProps;
    type OfficeSheetProps = UiOfficeSheetProps;
    type GenUiProps = UiGenUiProps;
    type ProgressCircleProps = UiProgressCircleProps;
    type EmbedProps = UiEmbedProps;
    type PerfChartProps = UiPerfChartProps;
    type Align = UiAlign;
    type Justify = UiJustify;
    type Direction = UiDirection;
    type EventKind = UiEventKind;
}

declare const ui: UiLibrary;
export = ui;
