import { BasicTool } from "./basic-tool"

export function SyntheticMessageNotice(props: {
  label: string
  body: string
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  return (
    <BasicTool
      icon="bubble-5"
      compact
      hasContent
      open={props.open}
      onOpenChange={props.onOpenChange}
      trigger={
        <bdi dir="auto" class="block truncate text-13-regular leading-text-compact text-v2-text-text-faint">
          {props.label}
        </bdi>
      }
    >
      <div
        dir="auto"
        class="select-text whitespace-pre-wrap break-words py-2 text-13-regular leading-text-base text-v2-text-text-base"
      >
        {props.body}
      </div>
    </BasicTool>
  )
}
