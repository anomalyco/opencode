import { Show } from "solid-js"
import { useMedia } from "../../context/media"
import { MediaPip } from "./pip"
import { MediaViewer } from "./viewer"

/** Renders the viewer and PiP. Mount it once, inside the dialog provider and above the routes. */
export function MediaHost() {
  const media = useMedia()
  return (
    <>
      <Show when={media.pip()} keyed>
        {(pip) => <MediaPip pip={pip} />}
      </Show>
      <Show when={media.viewer()} keyed>
        {(request) => <MediaViewer request={request} />}
      </Show>
    </>
  )
}
