import data from './benchmark-data.json'
import jsCapture from '../../bench/homepage/0.0.52-javascript.json?url&no-inline'
import phpCapture from '../../bench/homepage/0.0.52-php.json?url&no-inline'
import pyCapture from '../../bench/homepage/0.0.52-python.json?url&no-inline'
import startupCapture from '../../bench/homepage/0.0.52-startup.json?url&no-inline'

const suites = data.latest.runtimes
const downloads = { javascript: jsCapture, php: phpCapture, python: pyCapture }
export type Language = keyof typeof suites
export type ChartSettings = {
  build: 'release' | 'previous'
  params: URLSearchParams
  changeSetting: (key: 'bench' | 'build' | 'measure' | 'workload' | 'vs', value: string) => void
}
const formatMs = (ms: number) => ms.toLocaleString('en-US', {
  minimumFractionDigits: 2, maximumFractionDigits: ms < 1 ? 3 : 2,
})
const speedLabel = (value: number) => `${value.toFixed(value < 0.1 || (value !== 1 && Math.abs(value - 1) < .005) ? 3 : 2)}×`
function relativeSpeed(rows: { work: number[], wall: number[] }[], metric: 'work' | 'wall', baseline: number, index: number) {
  return Math.exp(rows.reduce((sum, row) =>
    sum + Math.log(row[metric][baseline] / row[metric][index]), 0) / rows.length)
}
const dateLabel = (day: string) => new Date(day + 'T00:00:00Z').toLocaleDateString('en-GB', {
  day: 'numeric', month: 'long', year: 'numeric', timeZone: 'UTC',
})

export const jsVersion = data.latest.version
export const jsScripts = suites.javascript.rows.length
export const jsWins = suites.javascript.rows.filter(row => row.wall[0] < row.wall[1]).length

export function RuntimeChart({ language, build, params, changeSetting }: ChartSettings & { language: Language }) {
  const suite = suites[language]
  const { engines, rows } = suite
  const startup = language !== 'javascript' ? data.latest.startup[language] : null
  const metric = language === 'javascript' || params.get('measure') === 'wall' ? 'wall' : 'work'
  // The two ZIPP releases bookend the reference runtimes in every capture.
  const last = engines.length - 1
  const [selected, other] = build === 'release' ? [0, last] : [last, 0]
  const references = engines.slice(1, last)
  const order = [selected, other, ...references.map((_, i) => i + 1)]
  const baseline = 1 + Math.max(0, references.findIndex(e => e.id === params.get('vs')))
  const label = (index: number) => index === 0 || index === last ? `ZIPP v${engines[index].version}` : engines[index].name
  const workload = params.get('workload')
  const selection = workload && rows.some(r => r.id === workload || (language !== 'php' && r.group === workload)) ? workload : 'all'
  const reference = engines[baseline].name
  const visible = rows.filter(row => selection === 'all' || row.group === selection || row.id === selection)
  const single = visible.length === 1
  // Equal weight per script. A value of 2 means twice the speed of the selected runtime.
  const speeds = engines.map((_, i) => relativeSpeed(visible, metric, baseline, i))
  const scale = Math.max(...speeds)
  const change = (1 / speeds[selected] - 1) * 100
  const wins = visible.filter(row => row[metric][selected] < row[metric][baseline]).length
  const comparison = change >= 100 ? `${(1 / speeds[selected]).toFixed(2)}× as long` :
    Math.abs(change) < .05 ? 'about the same time' :
    `${Math.abs(change).toFixed(1)}% ${change < 0 ? 'less' : 'more'} time`

  return (
    <div className="runtime-panel">
      <div className="runtime-options">
        <label>Workload
          <select value={selection} onChange={event => changeSetting('workload', event.target.value)}>
            <option value="all">All {rows.length} scripts</option>
            {language === 'javascript' && <>
              <option value="main">10 main workloads</option>
              <option value="diagnostic">3 diagnostic scripts</option>
            </>}
            {language === 'python' && <>
              <option value="macro">6 larger programs</option>
              <option value="micro">30 microbenchmarks</option>
            </>}
            {rows.map(row => <option key={row.id} value={row.id}>{row.name}</option>)}
          </select>
        </label>
        {language === 'javascript' ?
          <label>Compare ZIPP with
            <select value={engines[baseline].id} onChange={event => changeSetting('vs', event.target.value)}>
              {references.map(engine => <option key={engine.id} value={engine.id}>{engine.name}</option>)}
            </select>
          </label> :
          <label>Measure
            <select value={metric} onChange={event => changeSetting('measure', event.target.value)}>
              <option value="work">Work time</option>
              <option value="wall">Whole process</option>
            </select>
          </label>}
      </div>
      <div className="runtime-visual">
        <div className="runtime-bars">
          <div className="speed-guide"><span>Relative speed</span><span>Higher is faster →</span></div>
          {order.map(index => (
            <div key={engines[index].id} className={`speed-row engine-${index === selected ? 'zipp' : index === other ? 'other' : engines[index].id}`}>
              <div className="runtime-name"><b>{engines[index].name}</b><small>{engines[index].version}</small></div>
              <div className="speed-track" aria-hidden="true"><span style={{ width: `${speeds[index] / scale * 100}%` }} /></div>
              <strong>{speedLabel(speeds[index])}</strong>
            </div>
          ))}
        </div>
        <div className="runtime-summary" aria-live="polite" aria-atomic="true">
          <span>ZIPP vs {reference} · {metric === 'work' ? 'Work time' : 'Whole process'}</span>
          <p className={change < 0 ? 'less-time' : 'more-time'}>{comparison}</p>
          {single ? (
            <div>{formatMs(visible[0][metric][selected])} ms for {label(selected)} and {formatMs(visible[0][metric][baseline])} ms for {reference}.</div>
          ) : (
            <>
              <div>{wins === 0 && visible.every(row => row[metric][selected] > row[metric][baseline])
                ? <>{reference} was faster on <strong>all {visible.length}</strong> scripts.</>
                : <>{label(selected)} was faster on <strong>{wins} of {visible.length}</strong> scripts.</>}</div>
              <div className="win-grid" aria-hidden="true">
                {visible.map(row => <i key={row.id} className={row[metric][selected] < row[metric][baseline] ? 'won' : ''} />)}
              </div>
            </>
          )}
          <div className="version-comparison">v{engines[selected].version} ran at <b>{speedLabel(speeds[selected] / speeds[other])}</b> the speed of v{engines[other].version}.</div>
          <small>{single ? 'Median time' : 'Geometric mean of median ratios'} · {reference} = 1×</small>
        </div>
      </div>

      <p className="runtime-notes">
        {metric === 'wall' ? 'Whole process includes startup, script execution and exit.' :
          'Work time covers the timed function and any JIT compilation inside it. It excludes process startup.'}
        {' '}{language === 'javascript' && selection === 'all' && <>
          Across the ten main workloads, {label(selected)} ran at <strong>{speedLabel(relativeSpeed(rows.filter(r => r.group === 'main'), metric, baseline, selected))}</strong> the speed of {reference}.
          The full suite gives each of the three diagnostic scripts the same weight as a main workload.
        </>}
        {language === 'php' && <>The PHP CLI runs with <code>php -n</code>, without Xdebug, OPcache or JIT.</>}
        {language === 'python' && 'The ZIPP Python plugin runs 30 microbenchmarks and six larger programs. This comparison excludes Torch.'}
      </p>

      {startup && <div className="startup-check">
        <div><a href="/benchmarks/#startup-52">Startup check ↗</a><span>Print “ok” and exit · {startup.reps} launches per engine · separate from the suite</span></div>
        {[selected, other].map(index => <span key={index}>{label(index)} <b>{formatMs(index === 0 ? startup.zipp : startup.previous)} ms</b></span>)}
        <span>{reference} <b>{formatMs(startup.reference)} ms</b></span>
        <a href={startupCapture} download={`zipp-${data.latest.version}-startup.json`}>Startup data ↓</a>
      </div>}

      <details className="runtime-details" open={language === 'php'}>
        <summary>Median times in milliseconds</summary>
        <div className="timings-scroll" tabIndex={0} role="region" aria-label="Scroll to compare runtime timings">
          <table>
            <thead><tr><th scope="col">Script</th>{order.map(index =>
              <th key={index} scope="col">{label(index)}</th>)}</tr></thead>
            <tbody>{visible.map(row => <tr key={row.id}>
              <th scope="row">{row.name}</th>
              {order.map(index => <td key={index}>
                {row[metric][index] === Math.min(...row[metric]) ? <strong>{formatMs(row[metric][index])}</strong> : formatMs(row[metric][index])}
              </td>)}
            </tr>)}</tbody>
          </table>
        </div>
        <p>Lower times are faster. The quickest median in each row is in bold.</p>
      </details>
      <div className="runtime-source">
        <span>{dateLabel(suite.date)} · Windows 11 x64 · Ryzen 9 9950X3D · {suite.reps} runs per engine and script · Outputs matched</span>
        <a href={`/benchmarks/#${language}-52`}>Method and results ↗</a>
        <a href={downloads[language]} download={`zipp-${data.latest.version}-${language}.json`}>Raw timings ↓</a>
      </div>
    </div>
  )
}
