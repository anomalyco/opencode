# generate/image

## POST /api/experimental/generate/image (experimental)

Generate or edit images with an image model using the server's base configuration and return them as base64. Stateless: nothing is stored.

Body:
- `model: Model.Ref`
- `prompt: string`
- `images?: Generate.File[]`
- `n?: number`
- `aspect?: string` Aspect ratio as width:height, for example 16:9
- `resolution?: Generate.ImageResolution`

Returns: `GenerateImageResponse`

## Types

- `Generate.File`: `{ data: string; mime: string; name?: string }`
- `Generate.ImageOutput`: `{ type: "image"; data: string; mime: string; name?: string }`
- `Generate.ImageResolution`: `"1K" | "2K" | "4K" | string` Size tier such as 1K, 2K or 4K; 1K is about as many pixels as 1024x1024 at the requested aspect
- `Generate.ImageResult`: `{ images: Generate.ImageOutput[]; cost?: number; tokens?: Generate.Usage; native?: Record<string, unknown>; warnings?: string[] }`
- `Generate.Usage`: `{ input?: number; output?: number }` Token counts, when the provider reports them
- `GenerateImageResponse`: `{ data: Generate.ImageResult }`
- `Model.Ref`: `{ id: string; providerID: string; variant?: string }`
