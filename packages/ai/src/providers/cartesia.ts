import { CartesiaSpeech, DEFAULT_BASE_URL } from "../protocols/cartesia-speech.js"
import { Provider } from "../provider.js"

export type { CartesiaEncoding, CartesiaSpeechOptions } from "../protocols/cartesia-speech.js"

export const cartesia = Provider.make({
  id: "cartesia",
  baseURL: DEFAULT_BASE_URL,
  auth: Provider.apiKey("CARTESIA_API_KEY"),
  apis: { speech: CartesiaSpeech.api },
})

export type Settings = Provider.SettingsOf<typeof cartesia>

export * as Cartesia from "./cartesia.js"
