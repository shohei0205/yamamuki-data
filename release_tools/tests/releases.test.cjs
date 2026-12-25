const { test } = require("node:test")
const assert = require("node:assert/strict")
const path = require("node:path")
const { chromium } = require("playwright")

function release(tag_name, prerelease = false, name = tag_name) {
  return { tag_name, name, prerelease, published_at: "2026-12-01T00:00:00Z", assets: [] }
}

test("データセットごとの最新の正式版と一覧の絞り込み", async t => {
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH })
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 375, height: 800 } })
  const base = "https://example.org/releases/"
  await page.route(base + "**", route => {
    const file = new URL(route.request().url()).pathname.split("/").pop() || "index.html"
    if (file === "releases.json") {
      return route.fulfill({ json: [
        release("viewer-5"),
        release("osm-peaks-4", true, "山 + &"),
        release("gsi-photo-3", true),
        release("osm-peaks-2"),
        release("gsi-peaks-2"),
        release("gsi-terrain-2"),
        release("osm-peaks-1"),
      ] })
    }
    return route.fulfill({ path: path.resolve(__dirname, "../../site/releases", file) })
  })
  await page.goto(base + "?group=latest")
  const titles = page.locator(".release > a")
  await titles.first().waitFor()
  assert.deepEqual(await titles.allTextContents(), ["osm-peaks-2", "gsi-peaks-2", "gsi-terrain-2"])
  assert.equal(await page.locator("#state").isDisabled(), true)
  await page.fill("#query", "osm-peaks-1")
  assert.equal(await titles.count(), 0)

  await page.getByRole("button", { name: "山頂" }).click()
  await page.selectOption("#state", "preview")
  await page.fill("#query", "山 + &")
  const url = new URL(page.url())
  assert.deepEqual(Object.fromEntries(url.searchParams), { group: "peaks", state: "preview", q: "山 + &" })
  await page.reload()
  await titles.first().waitFor()
  assert.deepEqual(await titles.allTextContents(), ["山 + &"])
  assert.equal(await page.inputValue("#query"), "山 + &")
  assert.equal(await page.inputValue("#state"), "preview")
  await page.fill("#query", "")
  await page.selectOption("#state", "")
  assert.equal(page.url(), base + "?group=peaks")
  await page.getByRole("button", { name: "最新の正式版" }).click()
  assert.equal(page.url(), base + "?group=latest&state=stable")
  assert.equal(await titles.count(), 3)
})
