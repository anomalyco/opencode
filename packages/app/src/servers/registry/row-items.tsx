import { Menu } from "@opencode/ui/menu"
import { For, Show } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { useServerRowItems } from "@/runtime/plugin/servers"
import type { ServerConnection } from "@/runtime/server/registry"
import type { ServerActionsController } from "./controller"

/** Plugin "server.row" menu items for one server, placed inside that row's menu. */
export function ServerRowItems(props: { server: ServerConnection.Key; controller: ServerActionsController }) {
  const language = useLanguage()
  const items = useServerRowItems(() => props.server)
  const hidden = () => props.controller.connection.isHidden(props.server)
  const canHide = () => props.controller.connection.canHide(props.server)

  return (
    <>
      <For each={items()}>
        {(item) => (
          <Menu.Item disabled={item.enabled?.(props.server) === false} onSelect={() => item.run(props.server)}>
            {item.title}
          </Menu.Item>
        )}
      </For>
      <Show when={hidden()}>
        <Menu.Item onSelect={() => props.controller.connection.setHidden(props.server, false)}>
          {language.t("server.menu.show")}
        </Menu.Item>
      </Show>
      <Show when={!hidden() && canHide()}>
        <Menu.Item onSelect={() => props.controller.connection.setHidden(props.server, true)}>
          {language.t("server.menu.hide")}
        </Menu.Item>
      </Show>
    </>
  )
}
