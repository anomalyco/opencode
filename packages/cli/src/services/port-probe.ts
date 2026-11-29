import { Effect } from "effect"
import net from "node:net"

export * as PortProbe from "./port-probe"

// Best effort: answers whether the server can bind a port, and finds one it can. Binding is what the server
// does next, so a port another program holds fails here the same way it would fail the launch.

/** Whether the server can bind the port. Other bind errors carry no answer about the port, so launch reports them. */
export const free = (port: number, hostname: string) =>
  Effect.promise(async () => (await probe(port, hostname)) !== "in-use")

/** A port the OS reports as free, used when another program holds the default one. */
export const find = (hostname: string) =>
  Effect.promise(async () => {
    const found = await probe(0, hostname)
    return typeof found === "number" ? found : undefined
  })

function probe(port: number, hostname: string) {
  return new Promise<number | "in-use" | "failed">((resolve) => {
    const server = net.createServer()
    server.once("error", (error) => resolve("code" in error && error.code === "EADDRINUSE" ? "in-use" : "failed"))
    server.listen({ port, hostname }, () => {
      const address = server.address()
      const bound = typeof address === "object" && address !== null ? address.port : port
      server.close(() => resolve(bound))
    })
  })
}
