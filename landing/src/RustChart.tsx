import data from './benchmark-data.json'
import type { ChartSettings } from './RuntimeChart'
import capture from '../../bench/rust/0.0.50-windows.json?url&no-inline'

const rust = data.latest.rust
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
  const selected = build === 'release' ? 'current' : 'previous'
  const other = selected === 'current' ? 'previous' : 'current'
  const metric = params.get('measure') === 'wall' ? 'wall' : 'work'
  const versions = { current: `v${data.latest.version}`, previous: `v${data.latest.previous}` }
  const zipp = `ZIPP ${versions[selected]}`
  const rows = rust.rows.map(row => {
    const times = row[metric]
    const time = times[selected]
    return {
      ...row, time, native: times.native, other: times[other],
      nativeSpeed: time / times.native, releaseSpeed: times[other] / time,
      scale: Math.max(time, times.native, times[other]),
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
        <div>{zipp} vs {versions[other]}<strong>{speed(mean(rows.map(row => row.releaseSpeed)))}</strong></div>
        <p>Geometric means of {rows.length} median speed ratios. A result of 2× means twice the speed.</p>
      </div>
      <p className="runtime-notes">
        {metric === 'work'
          ? 'Work time covers the measured function and any JIT compilation inside it.'
          : 'Whole process includes launch, loading, execution, output and exit. ZIPP loads source while native Rust runs a compiled executable.'}
        {' '}Both measures exclude the separate <code>rustc</code> build.
        {' '}Times are medians in milliseconds. Shorter bars are faster within each row.
      </p>
      <div className="timings-scroll" tabIndex={0} role="region" aria-label="Scroll to compare Rust timings">
        <table>
          <caption className="sr-only">Rust {metric === 'work' ? 'work' : 'whole-process'} times in milliseconds and relative speeds</caption>
          <thead><tr>
            <th scope="col">Program</th><th scope="col">{zipp}</th><th scope="col">Native</th>
            <th scope="col">Native vs ZIPP</th>
            <th scope="col">ZIPP {versions[other]}</th><th scope="col">{versions[selected]} vs {versions[other]}</th>
            <th scope="col">rustc build</th>
          </tr></thead>
          <tbody>{rows.map(row => (
            <tr key={row.id}>
              <th scope="row">{row.name}</th>
              <Elapsed time={row.time} scale={row.scale} />
              <Elapsed time={row.native} scale={row.scale} />
              <td>{speed(row.nativeSpeed)}</td>
              <Elapsed time={row.other} scale={row.scale} />
              <td className={row.releaseSpeed >= 1 ? 'less-time' : 'more-time'}>{speed(row.releaseSpeed)}</td>
              <td>{ms(row.compileMs)}</td>
            </tr>
          ))}</tbody>
        </table>
      </div>
      <p className="runtime-notes">The last column shows a single native build per program with <code>rustc --edition=2021 -C opt-level=3</code>.</p>
      <div className="startup-check">
        <div><b>Startup check</b><span>Print “ok” and exit · {rust.reps} launches per engine · separate from the suite</span></div>
        <span>{zipp} <b>{ms(rust.startup[selected])} ms</b></span>
        <span>ZIPP {versions[other]} <b>{ms(rust.startup[other])} ms</b></span>
        <span>Native <b>{ms(rust.startup.native)} ms</b></span>
      </div>
      <div className="runtime-source">
        <span>Windows 11 x64 · Ryzen 9 9950X3D · {rust.reps} runs per engine and program · Outputs matched</span>
        <a href="/benchmarks/#rust-native">Method and results ↗</a>
        <a href={capture} download={`zipp-${data.latest.version}-rust.json`}>Raw timings ↓</a>
      </div>
    </div>
  )
}
