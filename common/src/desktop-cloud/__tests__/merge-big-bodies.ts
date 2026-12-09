import type { ArtifactKind } from '../artifacts'

/**
 * Three ~1 MiB bodies per kind for the merge's cost bound: a base, and two sides that each edit
 * it all over (every few dozen units), some units on both sides (disjoint fields, or different
 * words of one paragraph), so the merge walks every unit and merges inside some. Deterministic.
 */

const MIB = 1024 * 1024
const words = ['alpha', 'bravo', 'charlie', 'delta', 'echo', 'foxtrot', 'golf', 'hotel', 'india', 'juliet', 'kilo', 'lima']
const sentence = (n: number, length: number) => {
  const out: string[] = []
  for (let i = 0; out.join(' ').length < length; i += 1) out.push(`${words[(n * 7 + i * 3) % words.length]}${(n * 31 + i) % 97}`)
  return `${out.join(' ')}.`
}

/** How many items of `size` bytes fill about 1 MiB. */
const fill = (size: number) => Math.floor(MIB / size)

type Sides = { base: string; mine: string; theirs: string }

function jsonSides<T>(make: (i: number) => T, count: number, wrap: (items: T[]) => unknown, edit: (item: T, side: 'mine' | 'theirs', i: number) => T): Sides {
  const items = Array.from({ length: count }, (_, i) => make(i))
  const side = (name: 'mine' | 'theirs', every: number, offset: number) =>
    items.map((item, i) => ((i + offset) % every === 0 ? edit(structuredClone(item), name, i) : item))
  return { base: JSON.stringify(wrap(items)), mine: JSON.stringify(wrap(side('mine', 37, 0))), theirs: JSON.stringify(wrap(side('theirs', 41, 0))) }
}

export function bigBodies(kind: ArtifactKind): Sides {
  switch (kind) {
    case 'doc': {
      const count = fill(210)
      const blocks = Array.from({ length: count }, (_, i) => `Paragraph ${i}: ${sentence(i, 190)}`)
      // Mine changes the first word of every 37th paragraph, theirs the last word of every 41st:
      // a paragraph both touch (every 1517th) merges inside its text.
      const side = (every: number, change: (text: string) => string) => blocks.map((text, i) => (i % every === 0 ? change(text) : text))
      const join = (list: string[]) => `${list.join('\n\n')}\n`
      return {
        base: join(blocks),
        mine: join(side(37, (text) => text.replace(/^Paragraph/, 'Section'))),
        theirs: join(side(41, (text) => text.replace(/\.$/, '!'))),
      }
    }
    case 'sheet': {
      const rows = Math.floor(fill(20) / 4)
      const cells: Record<string, { v: string | number }> = {}
      for (let r = 1; r <= rows; r += 1) for (const col of ['A', 'B', 'C', 'D']) cells[`${col}${r}`] = { v: col === 'A' ? `name${r}` : r }
      const book = (edit?: (address: string, cell: { v: string | number }) => object) => ({
        version: 1,
        title: 'Big',
        tabs: [{ id: 'data', name: 'Data', cells: edit ? Object.fromEntries(Object.entries(cells).map(([a, c]) => [a, edit(a, c)])) : cells }],
      })
      const row = (address: string) => Number(address.slice(1))
      return {
        base: JSON.stringify(book()),
        mine: JSON.stringify(book((a, c) => (row(a) % 37 === 0 && a.startsWith('B') ? { v: -1 } : c))),
        theirs: JSON.stringify(book((a, c) => (row(a) % 41 === 0 ? (a.startsWith('B') ? { ...c, s: { bold: true } } : a.startsWith('C') ? { v: -2 } : c) : c))),
      }
    }
    case 'slides':
      return jsonSides(
        (i) => ({ id: `s${i}`, layout: 'title', title: `Slide ${i}`, elements: Array.from({ length: 8 }, (_, e) => ({ id: `e${i}-${e}`, type: 'text', text: sentence(i + e, 60), x: e * 10, y: e * 10, w: 200, h: 40 })) }),
        fill(1250),
        (slides) => ({ version: 1, title: 'Deck', aspect: '16:9', slides }),
        (slide: any, side) => {
          if (side === 'mine') slide.elements[0].x += 5
          else slide.elements[0].text += ' edited'
          return slide
        },
      )
    case 'whiteboard':
      return jsonSides(
        (i) => ({ id: `n${i}`, type: 'note', x: i, y: i, w: 160, h: 120, color: 'yellow', text: sentence(i, 80) }),
        fill(190),
        (elements) => ({ version: 1, title: 'Board', elements }),
        (note: any, side) => (side === 'mine' ? { ...note, x: note.x + 5 } : { ...note, text: `${note.text} edited` }),
      )
    case 'data':
      return jsonSides(
        (i) => ({ kind: 'text', id: `b${i}`, markdown: sentence(i, 120), width: 'half' }),
        fill(170),
        (blocks) => ({ version: 1, title: 'Dash', layout: 'grid', sources: [{ id: 'none', label: 'No data yet' }], datasets: [], blocks }),
        (block: any, side) => (side === 'mine' ? { ...block, width: 'full' } : { ...block, markdown: `${block.markdown} edited` }),
      )
    case 'design': {
      const frames = 200
      const per = Math.floor(fill(110) / frames)
      const leaf = (f: number, l: number) => ({ id: `l${f}-${l}`, type: 'text', style: 'body', text: sentence(f * per + l, 50) })
      const tree = (edit?: (node: any, f: number, l: number) => any) => ({
        version: 1,
        title: 'Site',
        boards: [
          {
            id: 'home', title: 'Home', x: 0, y: 0, w: 1440, h: 900,
            root: { id: 'root', type: 'frame', layout: 'stack-v', children: Array.from({ length: frames }, (_, f) => ({ id: `f${f}`, type: 'frame', layout: 'stack-v', children: Array.from({ length: per }, (_, l) => (edit ? edit(leaf(f, l), f, l) : leaf(f, l))) })) },
          },
        ],
      })
      return {
        base: JSON.stringify(tree()),
        mine: JSON.stringify(tree((node, f, l) => ((f * per + l) % 37 === 0 ? { ...node, style: 'title' } : node))),
        theirs: JSON.stringify(tree((node, f, l) => ((f * per + l) % 41 === 0 ? { ...node, text: `${node.text} edited` } : node))),
      }
    }
    case 'pdf': {
      const asset = '00000000-0000-0000-0000-000000000001'
      const pages = 50
      return jsonSides(
        // At the kind's cap of 2,000 marks; long notes make it 1 MiB.
        (i) => ({ id: `m${i}`, pageId: `p${i % pages}`, author: 'user', color: 'yellow', kind: 'highlight', rects: [{ x: 12, y: 15, width: 20, height: 10 }], text: sentence(i, 400) }),
        1900,
        (marks) => ({
          version: 1,
          sources: [{ assetId: asset, pageCount: pages, byteSize: 1024, pageDimensions: Array.from({ length: pages }, () => ({ width: 612, height: 792 })) }],
          pages: Array.from({ length: pages }, (_, p) => ({ id: `p${p}`, sourceAssetId: asset, sourcePageIndex: p, rotation: 0 })),
          marks,
          fields: {},
          flatten: false,
        }),
        (mark: any, side) => (side === 'mine' ? { ...mark, color: 'green' } : { ...mark, text: `${mark.text} edited` }),
      )
    }
    case 'video': {
      // A real project is far smaller (600 captions at most); long caption texts make it 1 MiB.
      const asset = '/_asset/11111111-1234-1234-1234-123456789abc'
      return jsonSides(
        (i) => ({ id: `k${i}`, assetRef: asset, text: sentence(i, 1600), sourceInFrame: i, sourceOutFrame: i + 10 }),
        600,
        (captions) => ({
          version: 1, title: 'Cut', fps: 30, aspect: 'landscape',
          media: [{ kind: 'video', assetRef: asset, name: 'Source', sourceDurationFrames: 9000 }],
          clips: [{ id: 'c1', kind: 'video', assetRef: asset, name: 'Source', sourceInFrame: 0, sourceOutFrame: 9000, muted: false, sourceDurationFrames: 9000 }],
          titles: [],
          captions,
        }),
        (caption: any, side) => (side === 'mine' ? { ...caption, sourceOutFrame: caption.sourceOutFrame + 1 } : { ...caption, text: `${caption.text} edited` }),
      )
    }
    default:
      throw new Error(`no big body for ${kind}`)
  }
}
