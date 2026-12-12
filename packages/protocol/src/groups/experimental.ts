import { Context } from "effect"
import { HttpApiMiddleware } from "effect/http-api"
import { ArtifactEndpoints } from "./artifact.js"
import { BlobEndpoints } from "./blob.js"
import { BrowserTunnelEndpoint } from "./experimental/browser-tunnel.js"
import { AutomationEndpoints } from "./automation.js"
import { EnvSecretEndpoints } from "./env-secret.js"
import { JobEndpoints } from "./job.js"
import { MachineEndpoints } from "./machine.js"
import { SpaceEndpoints } from "./space.js"
import { MediaGetEndpoint } from "./media.js"
import { PersistentPtyGroup } from "./persistent-pty.js"
import { makeProviderModelsEndpoints } from "./provider-models.js"
import { PushEndpoints } from "./push.js"

/** `server.experimental`: routes under /api/experimental, without compatibility guarantees. */
export const makeExperimentalGroup = <LocationId extends HttpApiMiddleware.AnyId, LocationService>(
  locationMiddleware: Context.Key<LocationId, LocationService>,
) =>
  PersistentPtyGroup.add(
    MediaGetEndpoint,
    ...BlobEndpoints,
    BrowserTunnelEndpoint,
    ...AutomationEndpoints,
    ...ArtifactEndpoints,
    ...EnvSecretEndpoints,
    ...JobEndpoints,
    ...MachineEndpoints,
    ...makeProviderModelsEndpoints(locationMiddleware),
    ...PushEndpoints,
    ...SpaceEndpoints,
  )
