import data from './benchmark-data.json'
import type { ChartSettings } from './RuntimeChart'
import capture from '../../bench/rust/2026-12-15-windows.json?url&no-inline'

const rust = data.preview.rust
const ms = (time: number) => time.toFixed(time < 1 ? 3 : 2)
const speed = (ratio: number) => `${ratio.toFixed(Math.abs(ratio - 1) < .005 ? 3 : 2)}×`
const mean = (values: number[]) => Math.exp(values.reduce((sum, value) => sum + Math.log(value), 0) / values.length)

function Elapsed({ time, scale }: { time: number; scale: number }) {
  return (
    <td className="rust-elapsed">
      {ms(time)}
      <span aria-hidden="true"><i style={{ width: `${100 * time / scale}%` }} /></span>
    </td>
  )
}

export function RustChart({ build, params, changeSetting }: ChartSettings) {
  const preview = build === 'preview'
  const metric = params.get('measure') === 'wall' ? 'wall' : 'work'
  const zipp = preview ? 'ZIPP preview' : `ZIPP v${data.latest.version}`
  const rows = rust.rows.map(row => {
    const times = row[metric]
    const time = times[build]
    return {
      ...row, time, native: times.native, before: times.before,
      nativeSpeed: time / times.native, previewSpeed: times.before / times.preview,
      scale: Math.max(time, times.native, preview ? times.before : 0),
    }
  })

  return (
    <div className="runtime-panel rust-chart">
      <div className="runtime-options">
        <span>{zipp} vs native Rust · {rust.compiler}</span>
        <label>Measure
          <select value={metric} onChange={event => changeSetting('measure', event.target.value)}>
            <option value="work">Work time</option>
            <option value="wall">Whole process</option>
          </select>
        </label>
      </div>
      <div className="rust-overview" aria-live="polite" aria-atomic="true">
        <span className="sr-only">{metric === 'work' ? 'Work time' : 'Whole process'} for {zipp}</span>
        <div>Native speed vs ZIPP<strong>{speed(mean(rows.map(row => row.nativeSpeed)))}</strong></div>
        {preview && <div>Preview speed vs earlier plugin<strong>{speed(mean(rows.map(row => row.previewSpeed)))}</strong></div>}
        <p>Geometric means of {rows.length} median speed ratios. A result of 2× means twice the speed.
          {preview && ' The earlier plugin is the original baseline on the same development CLI.'}</p>
      </div>
      <p className="runtime-notes">
        {metric === 'work'
          ? 'Work time covers the measured function and any JIT compilation inside it.'
          : 'Whole process includes launch, loading, execution, output and exit. ZIPP loads source while native Rust runs a compiled executable.'}
        {' '}Both measures exclude the separate <code>rustc</code> build.
        {' '}Times are medians in milliseconds. Shorter bars are faster within each row.
      </p>
      <div className="timings-scroll" tabIndex={0} role="region" aria-label="Scroll to compare Rust timings">
        <table className={preview ? 'rust-preview' : undefined}>
          <caption className="sr-only">Rust {metric === 'work' ? 'work' : 'whole-process'} times in milliseconds and relative speeds</caption>
          <thead><tr>
            <th scope="col">Program</th><th scope="col">{zipp}</th><th scope="col">Native</th>
            <th scope="col">Native vs ZIPP</th>
            {preview && <><th scope="col">Earlier plugin</th><th scope="col">Preview vs earlier</th></>}
            <th scope="col">rustc build</th>
          </tr></thead>
          <tbody>{rows.map(row => (
            <tr key={row.id}>
              <th scope="row">{row.name}</th>
              <Elapsed time={row.time} scale={row.scale} />
              <Elapsed time={row.native} scale={row.scale} />
              <td>{speed(row.nativeSpeed)}</td>
              {preview && <>
                <Elapsed time={row.before} scale={row.scale} />
                <td className={row.previewSpeed >= 1 ? 'less-time' : 'more-time'}>{speed(row.previewSpeed)}</td>
              </>}
              <td>{ms(row.compileMs)}</td>
            </tr>
          ))}</tbody>
        </table>
      </div>
      <p className="runtime-notes">The last column shows a single native build per program with <code>rustc --edition=2021 -C opt-level=3</code>.</p>
      <div className="startup-check">
        <div><b>Startup check</b><span>Print “ok” and exit · {rust.reps} launches per engine · separate from the suite</span></div>
        <span>{zipp} <b>{ms(rust.startup[build])} ms</b></span>
        <span>Native <b>{ms(rust.startup.native)} ms</b></span>
        {preview && <span>Earlier plugin <b>{ms(rust.startup.before)} ms</b></span>}
      </div>
      <div className="runtime-source">
        <span>Windows 11 x64 · Ryzen 9 9950X3D · {rust.reps} runs per engine and program · Outputs matched</span>
        <a href="/benchmarks/#rust-native">Method and results ↗</a>
        <a href={capture} download={`zipp-${rust.date}-rust.json`}>Raw timings ↓</a>
      </div>
    </div>
  )
}
