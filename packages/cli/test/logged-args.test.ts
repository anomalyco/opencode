import { expect, test } from "bun:test"
import { loggedArgs } from "../src/logged-args"

test.each([
  { args: ["service", "set", "password", "secret"], logged: ["service", "set", "password", "<redacted>"] },
  {
    args: ["--print-logs", "service", "set", "env", "KEY", "secret"],
    logged: ["--print-logs", "service", "set", "env", "KEY", "<redacted>"],
  },
  {
    args: ["mcp", "add", "example", "--url", "https://example.com", "--header", "Authorization=Bearer secret"],
    logged: ["mcp", "add", "example", "--url", "https://example.com", "--header", "<redacted>"],
  },
  {
    args: ["mcp", "add", "example", "--env=API_KEY=secret", "--", "server", "--env", "dev"],
    logged: ["mcp", "add", "example", "--env=<redacted>", "--", "server", "--env", "dev"],
  },
  { args: ["auth", "login", "--answer", "key=secret"], logged: ["auth", "login", "--answer", "<redacted>"] },
  {
    args: ["api", "POST", "/x", "-H", "Authorization: secret", "-H=X-Key: secret", "-d", '{"token":"secret"}'],
    logged: ["api", "POST", "/x", "-H", "<redacted>", "-H=<redacted>", "-d", "<redacted>"],
  },
  { args: ["api", '--data={"token":"secret"}'], logged: ["api", "--data=<redacted>"] },
  { args: ["run", "--model", "a/b", "hello"], logged: ["run", "--model", "a/b", "hello"] },
])("logs $args as $logged", ({ args, logged }) => {
  expect(loggedArgs(args)).toEqual([...logged])
})
