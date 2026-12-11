import { expect, test } from "bun:test"
import { webClick, webHref } from "./web-href"

test("network-path and explicit web links enter the same session link policy", () => {
  const base = "https://session.test/base/"
  expect(webHref("//other.test/path", base)).toBe("https://other.test/path")
  expect(webHref("http://other.test/path", base)).toBe("http://other.test/path")

  for (const path of ["/api/file", "report.html", "#part", "///etc/x", "//\\host/file", "file:///x"])
    expect(webHref(path, base)).toBeUndefined()
})

test("a plain or Shift click on a web link in the session screen is offered, marked alternate for Shift", () => {
  const base = "https://session.test/base/"
  document.body.innerHTML = `
    <div data-pane-row>
      <a id="web" href="https://other.test/path">web</a>
      <a id="file" href="report.html">file</a>
      <a id="download" href="https://other.test/x.zip" download>download</a>
    </div>
    <a id="outside" href="https://other.test/path">outside</a>`

  const click = (id: string, init?: MouseEventInit) => {
    const event = new MouseEvent("click", { bubbles: true, cancelable: true, button: 0, ...init })
    Object.defineProperty(event, "target", { value: document.getElementById(id) })

    return webClick(event, base)
  }

  expect(click("web")).toEqual({ href: "https://other.test/path", alternate: false })
  expect(click("web", { shiftKey: true })).toEqual({ href: "https://other.test/path", alternate: true })

  for (const init of [{ metaKey: true }, { ctrlKey: true }, { altKey: true }, { shiftKey: true, metaKey: true }, { button: 1 }])
    expect(click("web", init)).toBeUndefined()

  for (const id of ["file", "download", "outside"]) expect(click(id, { shiftKey: true })).toBeUndefined()
})
