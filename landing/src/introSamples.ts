// Sample output is displayed before a run. Tests execute each program with
// the same release module used by the Worker and check this preview.
export const introSamples = [
  {
    id: 'wave',
    title: 'Draw a wave',
    blurb: 'Turn a sine wave into a tiny text chart.',
    source: `const bars = "▁▂▃▄▅▆▇█"
let wave = ""

for (let i = 0; i < 24; i++) {
  const y = Math.sin(i * 0.5)
  wave += bars[Math.round((y + 1) * 3.5)]
}

console.log(wave)`,
    preview: '▅▆▇██▇▅▃▂▁▁▂▄▅▇██▇▆▄▃▁▁▁',
  },
  {
    id: 'colour',
    title: 'Mix a colour',
    blurb: 'Convert RGB bytes into a CSS colour.',
    source: `const rgb = new Uint8Array([196, 181, 253])

function hex(byte) {
  return byte.toString(16).padStart(2, "0")
}

const colour = Array.from(rgb, hex).join("")
console.log("#" + colour)`,
    preview: '#c4b5fd',
  },
  {
    id: 'words',
    title: 'Find repeated words',
    blurb: 'Use a regex and a Set to remove duplicates.',
    source: `const text = "Run here, run anywhere."
const words = text.toLowerCase()
  .match(/[a-z]+/g)

const unique = new Set(words)

console.log([...unique].join(" / "))`,
    preview: 'run / here / anywhere',
  },
]
