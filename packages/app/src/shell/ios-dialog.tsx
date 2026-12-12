import { createSignal, onCleanup } from "solid-js"
import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { Dialog, DialogBody, DialogFooter, DialogHeader, DialogTitleGroup } from "@opencode/ui/dialog"
import { encode } from "@opencode/util/qr"
import { writeClipboard } from "@opencode/session-ui/copy"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { showToast } from "@/shell/notifications/toast"
import "./ios-dialog.css"

export const IOS_APP_STORE_URL = "https://apps.apple.com/us/app/opencode/id6788226734"

const QR_MODULES = encode(IOS_APP_STORE_URL)
const QR_SIZE = QR_MODULES.length
const QR_PATH = QR_MODULES.flatMap((row, y) => row.flatMap((dark, x) => (dark ? [`M${x},${y}h1v1h-1z`] : []))).join("")

export function openIosAppDialog(dialog: ReturnType<typeof useDialog>) {
  void dialog.show(() => <DialogIosApp />)
}

export function DialogIosApp() {
  const dialog = useDialog()
  const language = useLanguage()
  const platform = usePlatform()
  const [copied, setCopied] = createSignal(false)
  let copyTimer: ReturnType<typeof setTimeout> | undefined

  onCleanup(() => clearTimeout(copyTimer))

  const copyLink = () => {
    void Promise.try(() =>
      platform.writeClipboardText
        ? platform.writeClipboardText(IOS_APP_STORE_URL).then(() => true)
        : writeClipboard(IOS_APP_STORE_URL),
    ).then(
      (ok) => {
        if (!ok) {
          showToast({ variant: "error", title: language.t("ios.dialog.copyFailed") })
          return
        }

        setCopied(true)
        clearTimeout(copyTimer)
        copyTimer = setTimeout(() => setCopied(false), 2000)
      },
      () => {
        showToast({ variant: "error", title: language.t("ios.dialog.copyFailed") })
      },
    )
  }

  const openStore = () => {
    platform.openExternal(IOS_APP_STORE_URL)
    dialog.close()
  }

  return (
    <Dialog fit>
      <DialogHeader>
        <DialogTitleGroup title={language.t("ios.dialog.title")} description={language.t("ios.dialog.description")} />
      </DialogHeader>
      <DialogBody class="ios-dialog-body">
        <div class="ios-dialog-qr-frame">
          <svg
            class="ios-dialog-qr"
            viewBox={`0 0 ${QR_SIZE} ${QR_SIZE}`}
            shape-rendering="crispEdges"
            role="img"
            aria-label={language.t("ios.dialog.qrAlt")}
          >
            <path d={QR_PATH} fill="#000000" />
          </svg>
        </div>
        <p class="ios-dialog-url" dir="ltr">
          apps.apple.com/us/app/opencode/id6788226734
        </p>
      </DialogBody>
      <DialogFooter>
        <Button variant="ghost" onClick={copyLink}>
          {language.t(copied() ? "common.copied" : "ios.dialog.copyLink")}
        </Button>
        <Button variant="contrast" onClick={openStore}>
          {language.t("ios.dialog.openStore")}
        </Button>
      </DialogFooter>
    </Dialog>
  )
}
