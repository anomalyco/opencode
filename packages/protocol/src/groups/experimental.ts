import { ArtifactEndpoints } from "./artifact.js"
import { BlobEndpoints } from "./blob.js"
import { BrowserTunnelEndpoint } from "./experimental/browser-tunnel.js"
import { AutomationEndpoints } from "./automation.js"
import { JobEndpoints } from "./job.js"
import { MachineEndpoints } from "./machine.js"
import { SpaceEndpoints } from "./space.js"
import { MediaGetEndpoint } from "./media.js"
import { PersistentPtyGroup } from "./persistent-pty.js"
import { PushEndpoints } from "./push.js"
import { Context } from "effect"
import { HttpApiMiddleware } from "effect/http-api"
import { makeWebServerEndpoints } from "./experimental/web-server.js"

/** `server.experimental`: routes under /api/experimental, without compatibility guarantees. */
const existingEndpoints = [
  MediaGetEndpoint,
  ...BlobEndpoints,
  BrowserTunnelEndpoint,
  ...AutomationEndpoints,
  ...ArtifactEndpoints,
  ...JobEndpoints,
  ...MachineEndpoints,
  ...PushEndpoints,
  ...SpaceEndpoints,
] as const

export const ExperimentalGroup = PersistentPtyGroup.add(...existingEndpoints)

export const makeExperimentalGroup = <LocationId extends HttpApiMiddleware.AnyId, LocationService>(
  locationMiddleware: Context.Key<LocationId, LocationService>,
) => ExperimentalGroup.add(...makeWebServerEndpoints(locationMiddleware))
