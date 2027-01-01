import { ArtifactEndpoints } from "./artifact.js"
import { BlobEndpoints } from "./blob.js"
import { BrowserTunnelEndpoints } from "./experimental/browser-tunnel.js"
import { AutomationEndpoints } from "./automation.js"
import { DeviceEndpoints } from "./device.js"
import { JobEndpoints } from "./job.js"
import { SpaceEndpoints } from "./space.js"
import { MediaGetEndpoint } from "./media.js"
import { PersistentPtyGroup } from "./persistent-pty.js"
import { PushEndpoints } from "./push.js"
import { SecretEndpoints } from "./secret.js"

/** `server.experimental`: routes under /api/experimental, without compatibility guarantees. */
export const ExperimentalGroup = PersistentPtyGroup.add(
  MediaGetEndpoint,
  ...BlobEndpoints,
  ...BrowserTunnelEndpoints,
  ...AutomationEndpoints,
  ...ArtifactEndpoints,
  ...DeviceEndpoints,
  ...JobEndpoints,
  ...PushEndpoints,
  ...SpaceEndpoints,
  ...SecretEndpoints,
)
