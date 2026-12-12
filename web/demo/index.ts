import { startMapLibre } from 'maplibre-rs'

// `?style=<url>` loads any style; `?example=<path>` instead imports a same-origin module whose
// default export returns a style document and whose `run` export, if any, is called with the
// started map. `?projection=globe|mercator|vertical-perspective`
// overrides the projection, and `?lat=`, `?lon=`, `?zoom=`, `?pitch=`, `?bearing=` override the
// initial camera. Without a style URL or example the MapLibre demotiles world style is shown on
// the globe.
const params = new URLSearchParams(location.search)
const customStyleUrl = params.get('style')
const examplePath = params.get('example')
const styleUrl = customStyleUrl ?? 'https://demotiles.maplibre.org/style.json'
const projection =
  params.get('projection') ?? (customStyleUrl || examplePath ? null : 'globe')

const numberParam = (name: string): number | null => {
  const raw = params.get(name)
  if (raw === null || raw.trim() === '') return null
  const parsed = Number(raw)
  return Number.isFinite(parsed) ? parsed : null
}

const fetchStyle = async (): Promise<any> => {
  const response = await fetch(styleUrl)
  if (!response.ok) {
    throw new Error(`${response.status} ${response.statusText}`)
  }
  return response.json()
}

// Only modules of the page's own origin run, so a link cannot make the page execute foreign code.
const importExample = async (path: string): Promise<any> => {
  const url = new URL(path, location.href)
  if (url.origin !== location.origin) {
    throw new Error(`example ${path} is not on ${location.origin}`)
  }
  return import(/* @vite-ignore */ url.href)
}

const example = examplePath ? importExample(examplePath) : null

const renderAttribution = (entries: string[]) => {
  const unique = [...new Set(entries.map((e) => e.trim()).filter(Boolean))]
  let bar = document.getElementById('maplibre-attribution')
  if (unique.length === 0) {
    bar?.remove()
    return
  }
  if (!bar) {
    bar = document.createElement('div')
    bar.id = 'maplibre-attribution'
    bar.style.cssText =
      'position:absolute;right:6px;bottom:6px;z-index:10;max-width:calc(100% - 12px);' +
      'padding:2px 8px;border-radius:4px;background:rgba(255,255,255,0.82);color:#222;' +
      'font:11px/1.45 system-ui,-apple-system,sans-serif;pointer-events:auto;' +
      'box-shadow:0 1px 3px rgba(0,0,0,0.2);'
    document.body.appendChild(bar)
  }
  bar.replaceChildren()
  const parser = new DOMParser()
  unique.forEach((raw, idx) => {
    if (idx > 0) bar!.appendChild(document.createTextNode(' | '))
    const doc = parser.parseFromString(raw, 'text/html')
    const appendSafe = (node: ChildNode, target: HTMLElement) => {
      if (node.nodeType === Node.TEXT_NODE) {
        target.appendChild(document.createTextNode(node.textContent ?? ''))
      } else if (node.nodeType === Node.ELEMENT_NODE) {
        const el = node as HTMLElement
        if (el.tagName === 'A') {
          const href = el.getAttribute('href') ?? ''
          if (/^https?:\/\//i.test(href)) {
            const a = document.createElement('a')
            a.href = href
            a.target = '_blank'
            a.rel = 'noopener noreferrer'
            a.style.cssText = 'color:#1a5fb4;text-decoration:none;'
            a.textContent = el.textContent ?? href
            target.appendChild(a)
            return
          }
        }
        el.childNodes.forEach((child) => appendSafe(child, target))
      }
    }
    doc.body.childNodes.forEach((child) => appendSafe(child, bar!))
  })
}

const syncStyleAttribution = (style: any) => {
  const sources = style?.sources && typeof style.sources === 'object' ? Object.values(style.sources) : []
  const collected: string[] = []
  const tileJsonUrls: string[] = []
  for (const src of sources as any[]) {
    if (typeof src?.attribution === 'string' && src.attribution.trim()) {
      collected.push(src.attribution)
    } else if (typeof src?.url === 'string' && /^https?:\/\//i.test(src.url)) {
      tileJsonUrls.push(src.url)
    }
  }
  renderAttribution(collected)
  for (const url of tileJsonUrls) {
    fetch(url)
      .then((res) => (res.ok ? res.json() : null))
      .then((tj) => {
        if (typeof tj?.attribution === 'string' && tj.attribution.trim()) {
          collected.push(tj.attribution)
          renderAttribution(collected)
        }
      })
      .catch(() => {})
  }
}

const loadStyle = async (): Promise<string | undefined> => {
  const source = examplePath ?? styleUrl
  try {
    const module = await example
    const style = module
      ? typeof module.default === 'function' ? await module.default() : module.default
      : await fetchStyle()
    if (projection) {
      style.projection = { type: projection }
    }
    const lat = numberParam('lat')
    const lon = numberParam('lon')
    if (lat !== null || lon !== null) {
      const base = Array.isArray(style.center) ? style.center : [0, 0]
      style.center = [lon ?? base[0], lat ?? base[1]]
    }
    const zoom = numberParam('zoom')
    if (zoom !== null) style.zoom = zoom
    const pitch = numberParam('pitch')
    if (pitch !== null) style.pitch = pitch
    const bearing = numberParam('bearing')
    if (bearing !== null) style.bearing = bearing
    syncStyleAttribution(style)
    return JSON.stringify(style)
  } catch (error) {
    console.error(`Cannot load style ${source}, falling back to the built-in style`, error)
    return undefined
  }
}

const start = async () => {
  const map = await startMapLibre(undefined, undefined, loadStyle())
  const module = await example?.catch(() => null)
  if (map && typeof module?.run === 'function') {
    await module.run(map)
  }
}

start()
