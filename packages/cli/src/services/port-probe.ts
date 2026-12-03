import { Effect } from "effect"
import net from "node:net"

export * as PortProbe from "./port-probe"

// Best effort: answers whether the server can bind a port, and finds one it can. Binding is what the server
// does next, so a port another program holds fails here the same way it would fail the launch.

/** How many ports a fallback scan tries before it leaves the port alone. */
export const attempts = 32

/** Whether the server can bind the port. Other bind errors carry no answer about the port, so launch reports them. */
export const free = (port: number, hostname: string) =>
  Effect.promise(async () => (await probe(port, hostname)) !== "in-use")

/**
 * Where a fallback scan looks: the 0x7000 block, which is below the Linux ephemeral range (32768-60999) that hands
 * the default port to unrelated programs. The low 12 bits are kept, so 0xC0DE becomes 0x70DE, and the index walks
 * up the block, wrapping inside it.
 */
export function candidate(port: number, index = 0) {
  return 0x7000 | ((port + index) & 0xfff)
}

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
