import { Button } from "@opencode/ui/button"
import { Dialog, DialogFooter, DialogHeader, DialogTitleGroup } from "@opencode/ui/dialog"
import { useLanguage } from "@/runtime/i18n/language"

/** Asks before removing an attachment the message mentions, since its mentions go with it. Focuses Cancel. */
export function AttachmentRemoveDialog(props: { filename: string; done: (confirmed: boolean) => void }) {
  const language = useLanguage()

  return (
    <Dialog fit>
      <DialogHeader hideClose>
        <DialogTitleGroup
          title={language.t("prompt.attachment.remove.title", { name: props.filename })}
          description={language.t("prompt.attachment.remove.description")}
        />
      </DialogHeader>
      <DialogFooter>
        <Button variant="ghost" autofocus onClick={() => props.done(false)}>
          {language.t("common.cancel")}
        </Button>
        <Button variant="danger" onClick={() => props.done(true)}>
          {language.t("prompt.attachment.remove.confirm")}
        </Button>
      </DialogFooter>
    </Dialog>
  )
}
