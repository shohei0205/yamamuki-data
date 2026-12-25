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
        release("landmarks-3", true),
        release("landmarks-2"),
        release("gsi-lakes-dams-1"),
        release("peaks-1"),
        release("gsi-terrain-2"),
        release("osm-peaks-1"),
      ] })
    }
    return route.fulfill({ path: path.resolve(__dirname, "../../site/releases", file) })
  })
  const titles = page.locator(".release > a")
  for (const suffix of ["", "?group=latest"]) {
    await page.goto(base + suffix)
    await titles.first().waitFor()
    assert.equal(await page.getByRole("button", { name: "最新の正式版" }).getAttribute("aria-pressed"), "true")
    assert.deepEqual(await titles.allTextContents(), ["osm-peaks-2", "gsi-peaks-2", "landmarks-2", "gsi-lakes-dams-1", "gsi-terrain-2"])
    assert.equal(await page.locator("#release-group-gsi-terrain").innerText(), "国土地理院の地形")
    assert.equal(await page.locator("#state").isDisabled(), true)
  }
  await page.fill("#query", "osm-peaks-1")
  assert.equal(await titles.count(), 0)

  await page.getByRole("button", { name: "地点" }).click()
  await page.selectOption("#state", "preview")
  await page.fill("#query", "山 + &")
  await page.waitForURL(url => url.searchParams.get("q") === "山 + &")
  const url = new URL(page.url())
  assert.deepEqual(Object.fromEntries(url.searchParams), { group: "points", state: "preview", q: "山 + &" })
  await page.reload()
  await titles.first().waitFor()
  assert.deepEqual(await titles.allTextContents(), ["山 + &"])
  assert.equal(await page.inputValue("#query"), "山 + &")
  assert.equal(await page.inputValue("#state"), "preview")
  await page.fill("#query", "")
  await page.selectOption("#state", "")
  await page.waitForURL(base + "?group=points")
  assert.equal(await page.locator("#release-group-landmarks").innerText(), "ランドマーク")
  assert.equal(await page.locator("#release-group-gsi-lakes-dams").innerText(), "国土地理院の湖沼・ダム")
  assert.ok((await titles.allTextContents()).includes("peaks-1"))
  await page.goto(base + "?group=peaks&state=preview&q=landmarks")
  await page.waitForURL(base + "?group=points&state=preview&q=landmarks")
  await titles.first().waitFor()
  assert.deepEqual(await titles.allTextContents(), ["landmarks-3"])
  await page.fill("#query", "")
  await page.getByRole("button", { name: "最新の正式版" }).click()
  await page.waitForURL(base + "?group=latest&state=stable")
  assert.equal(await titles.count(), 5)
})
