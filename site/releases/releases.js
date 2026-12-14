"use strict"

const repository = "shohei0205/yamamuki-data"
const releaseBase = `https://github.com/${repository}/releases`
const categories = new Map([
  ["osm-peaks", { label: "OpenStreetMap の山頂", directory: "points/osm-peaks" }],
  ["gsi-peaks", { label: "国土地理院の山頂", directory: "points/gsi-peaks" }],
  ["gsi-terrain", { label: "地形", directory: "terrain" }],
  ["surface", { label: "地表", directory: "surface" }],
  ["viewer", { label: "データビューワ", directory: "viewer" }],
  ["other", { label: "その他", directory: "" }],
])
const surfaceDatasets = new Map([
  ["esa-worldcover", { label: "ESA WorldCover", directory: "surface/esa_worldcover" }],
  ["gsi-elevation", { label: "標高", directory: "surface/gsi_elevation" }],
])
const surfaceFilter = document.querySelector("#surface-filter")
const surfaceDataset = document.querySelector("#surface-dataset")
for (const [key, { label }] of surfaceDatasets) {
  const option = element("option", label)
  option.value = key
  surfaceDataset.append(option)
}
const categoryButtons = document.querySelector("#categories")
const state = document.querySelector("#state")
const query = document.querySelector("#query")
const status = document.querySelector("#status")
const results = document.querySelector("#results")
const filters = document.querySelector("#filters")
const retry = document.querySelector("#retry")
const date = new Intl.DateTimeFormat("ja-JP", { dateStyle: "medium", timeZone: "Asia/Tokyo" })
const size = new Intl.NumberFormat("ja-JP", { maximumFractionDigits: 1 })
let releases = []
let selectedCategory

function element(tag, text, className) {
  const node = document.createElement(tag)
  if (text !== undefined) node.textContent = text
  if (className) node.className = className
  return node
}

async function fetchReleases() {
  const response = await fetch("releases.json", { cache: "no-cache" })
  if (!response.ok) throw new Error(`releases.json: ${response.status}`)
  const items = await response.json()
  return items.map(item => {
    const dataset = [...surfaceDatasets.keys()].find(key => item.tag_name.startsWith(`${key}-`))
    const category = dataset ? "surface" :
      [...categories.keys()].find(key => key !== "surface" && item.tag_name.startsWith(`${key}-`)) ?? "other"
    return { ...item, dataset, category, state: item.prerelease ? "preview" : "stable" }
  })
}

function assetSize(bytes) {
  if (bytes >= 1024 ** 3) return `${size.format(bytes / 1024 ** 3)} GiB`
  if (bytes >= 1024 ** 2) return `${size.format(bytes / 1024 ** 2)} MiB`
  if (bytes >= 1024) return `${size.format(bytes / 1024)} KiB`
  return `${size.format(bytes)} B`
}

function releaseRow(item) {
  const row = element("li", undefined, "release")
  const tag = encodeURIComponent(item.tag_name)
  const title = element("a", item.name || item.tag_name)
  title.href = `${releaseBase}/tag/${tag}`
  const time = element("time", date.format(new Date(item.published_at)))
  time.dateTime = item.published_at
  const preview = item.state === "preview"
  const meta = element("div", undefined, "meta")
  meta.append(element("span", preview ? "試用版" : "正式版", preview ? "badge preview" : "badge"), time)
  if (item.dataset) meta.append(element("span", surfaceDatasets.get(item.dataset).label, "badge"))
  if (item.name && item.name !== item.tag_name) meta.append(element("code", item.tag_name))
  row.append(title, meta)
  const assets = item.assets
  if (assets.length) {
    const details = element("details")
    const list = element("ul")
    for (const asset of assets) {
      const entry = element("li")
      const link = element("a", asset.name)
      link.href = `${releaseBase}/download/${tag}/${encodeURIComponent(asset.name)}`
      entry.append(link, ` (${assetSize(asset.size)})`)
      list.append(entry)
    }
    details.append(element("summary", `添付ファイル ${assets.length} 件`), list)
    row.append(details)
  }
  return row
}

function render() {
  surfaceFilter.hidden = selectedCategory !== "surface"
  const dataset = surfaceFilter.hidden ? "" : surfaceDataset.value
  const term = query.value.trim().toLowerCase()
  const matches = releases.filter(item =>
    item.category === selectedCategory &&
    (!dataset || item.dataset === dataset) &&
    (!state.value || item.state === state.value) &&
    `${item.name ?? ""} ${item.tag_name}`.toLowerCase().includes(term)
  )
  status.textContent = matches.length ? `${matches.length} 件` : "該当するリリースがありません。"
  results.replaceChildren()
  const group = categories.get(selectedCategory)
  if (!group) return
  const section = element("section")
  const heading = element("h2", group.label)
  heading.id = "release-group"
  section.setAttribute("aria-labelledby", heading.id)
  const directory = surfaceDatasets.get(dataset)?.directory ?? group.directory
  const source = element("a", directory ? "リポジトリのフォルダ" : "リポジトリのトップ")
  source.href = `https://github.com/${repository}${directory ? `/tree/main/${directory}` : ""}`
  const header = element("div", undefined, "group-heading")
  header.append(heading, source)
  section.append(header)
  if (matches.length) {
    const list = element("ul", undefined, "releases")
    list.append(...matches.map(releaseRow))
    section.append(list)
  }
  results.append(section)
}

function showCategories() {
  const available = new Set(releases.map(item => item.category))
  selectedCategory = releases[0]?.category
  categoryButtons.replaceChildren()
  for (const [key, { label }] of categories) {
    if (!available.has(key)) continue
    const button = element("button", label)
    button.type = "button"
    button.setAttribute("aria-pressed", String(key === selectedCategory))
    button.addEventListener("click", () => {
      categoryButtons.querySelector('[aria-pressed="true"]')?.setAttribute("aria-pressed", "false")
      button.setAttribute("aria-pressed", "true")
      selectedCategory = key
      render()
    })
    categoryButtons.append(button)
  }
}

async function load() {
  retry.hidden = true
  status.textContent = "リリースを読み込んでいます…"
  try {
    releases = await fetchReleases()
    showCategories()
    filters.hidden = releases.length === 0
    render()
  } catch {
    status.textContent = "リリースを取得できませんでした。再読み込みするか、GitHub Releases を開いてください。"
    retry.hidden = false
  }
}

surfaceDataset.addEventListener("change", render)
state.addEventListener("change", render)
query.addEventListener("input", render)
retry.addEventListener("click", load)
load()
