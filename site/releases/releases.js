"use strict"

const repository = "shohei0205/yamamuki-data"
const releaseBase = `https://github.com/${repository}/releases`
const hiddenReleaseTags = new Set(["peaks-20261007T084736Z-37595744056-1"])
const categories = new Map([
  ["points", { label: "地点", directory: "points" }],
  ["terrain", { label: "地形", directory: "terrain" }],
  ["surface", { label: "地表", directory: "surface" }],
  ["viewer", { label: "データビューワ", directory: "viewer" }],
])
const datasets = new Map([
  ["osm-peaks", { category: "points", label: "OpenStreetMap の山頂", directory: "points/osm-peaks" }],
  ["gsi-peaks", { category: "points", label: "国土地理院の山頂", directory: "points/gsi-peaks" }],
  ["landmarks", { category: "points", label: "ランドマーク", directory: "points/landmarks" }],
  ["gsi-lakes-dams", { category: "points", label: "国土地理院の湖沼・ダム", directory: "points/gsi-lakes-dams" }],
  ["gsi-terrain", { category: "terrain", label: "国土地理院の地形", directory: "terrain/gsi_dem" }],
  ["esa-worldcover", { category: "surface", label: "ESA WorldCover", directory: "surface/esa_worldcover" }],
  ["gsi-photo", { category: "surface", label: "国土地理院の写真", directory: "surface/gsi_photo" }],
  ["gsi-elevation", { category: "surface", label: "国土地理院の標高", directory: "surface/gsi_elevation" }],
])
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
  return items.filter(item => !hiddenReleaseTags.has(item.tag_name)).map(item => {
    const dataset = [...datasets.keys()].find(key => item.tag_name.startsWith(`${key}-`))
    const category = datasets.get(dataset)?.category ??
      (item.tag_name.startsWith("peaks-") ? "points" : undefined) ??
      [...categories.keys()].find(key => item.tag_name.startsWith(`${key}-`))
    return { ...item, dataset, category, state: item.prerelease ? "preview" : "stable" }
  }).filter(item => item.category)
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
      if (/^(osm|gsi)-all-points(\.json\.gz|-manifest\.json)$/.test(asset.name)) entry.append("参考用　")
      entry.append(link, ` (${assetSize(asset.size)})`)
      list.append(entry)
    }
    details.append(element("summary", `添付ファイル ${assets.length} 件`), list)
    row.append(details)
  }
  return row
}

function releaseSection(key, { label, directory }, matches) {
  const section = element("section")
  const heading = element("h2", label)
  heading.id = `release-group-${key}`
  section.setAttribute("aria-labelledby", heading.id)
  const source = element("a", directory ? "リポジトリのフォルダ" : "リポジトリのトップ")
  source.href = `https://github.com/${repository}${directory ? `/tree/main/${directory}` : ""}`
  const header = element("div", undefined, "group-heading")
  header.append(heading, source)
  section.append(header)
  if (matches.length) {
    const list = element("ul", undefined, "releases")
    list.append(...matches.map(releaseRow))
    section.append(list)
  } else {
    section.append(element("p", "該当するリリースがありません。"))
  }
  return section
}

function selectCategory(key) {
  selectedCategory = key
  if (state.disabled) state.value = ""
  state.disabled = key === "latest"
  if (state.disabled) state.value = "stable"
}

function updateFilters() {
  const url = new URL(window.location.href)
  url.searchParams.set("group", selectedCategory)
  for (const [key, value] of [["state", state.value], ["q", query.value]]) {
    if (value) url.searchParams.set(key, value)
    else url.searchParams.delete(key)
  }
  window.history.replaceState(window.history.state, "", url)
  render()
}

function render() {
  const term = query.value.trim().toLowerCase()
  const latest = selectedCategory === "latest"
  const candidates = latest
    // releases.json は公開日時の降順。検索の前に各データセットの正式版を 1 件に絞る。
    ? [...datasets.keys()].map(key => releases.find(item =>
        item.dataset === key && item.state === "stable"
      )).filter(Boolean)
    : releases.filter(item => item.category === selectedCategory && (!state.value || item.state === state.value))
  const matches = candidates.filter(item =>
    `${item.name ?? ""} ${item.tag_name}`.toLowerCase().includes(term)
  )
  status.textContent = `${matches.length} 件`
  results.replaceChildren()

  const sections = element("div", undefined, "release-groups")
  if (latest) {
    for (const item of matches) {
      sections.append(releaseSection(item.dataset, datasets.get(item.dataset), [item]))
    }
    if (!matches.length) status.textContent = "該当する正式版がありません。"
    results.append(sections)
    return
  }
  const group = categories.get(selectedCategory)
  if (!group) return
  const groupDatasets = [...datasets].filter(([, dataset]) => dataset.category === selectedCategory)
  for (const [key, dataset] of groupDatasets) {
    sections.append(releaseSection(key, dataset, matches.filter(item => item.dataset === key)))
  }
  const uncategorized = matches.filter(item => !item.dataset)
  if (!groupDatasets.length || uncategorized.length) {
    sections.append(releaseSection(selectedCategory, group, uncategorized))
  }
  results.append(sections)
}

function showCategories() {
  const available = new Set(releases.map(item => item.category))
  available.add("latest")
  const params = new URLSearchParams(window.location.search)
  // 旧リンクの検索語や公開状態を保ったまま地点一覧に移す。
  if (params.get("group") === "peaks") {
    params.set("group", "points")
    window.history.replaceState(window.history.state, "", "?" + params + window.location.hash)
  }
  const requested = params.get("group")
  query.value = params.get("q") ?? ""
  state.value = params.get("state") ?? ""
  if (state.selectedIndex < 0) state.value = ""
  selectCategory(available.has(requested) ? requested : "latest")
  categoryButtons.replaceChildren()
  for (const [key, { label }] of [["latest", { label: "最新の正式版" }], ...categories]) {
    if (!available.has(key)) continue
    const button = element("button", label)
    button.type = "button"
    button.setAttribute("aria-pressed", String(key === selectedCategory))
    button.addEventListener("click", () => {
      categoryButtons.querySelector('[aria-pressed="true"]')?.setAttribute("aria-pressed", "false")
      button.setAttribute("aria-pressed", "true")
      selectCategory(key)
      updateFilters()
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

state.addEventListener("change", updateFilters)
query.addEventListener("input", updateFilters)
retry.addEventListener("click", load)
load()
