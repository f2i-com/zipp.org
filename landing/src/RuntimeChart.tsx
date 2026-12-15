import data from './benchmark-data.json'
import jsCapture from '../../bench/homepage/0.0.49-javascript.json?url&no-inline'
import phpCapture from '../../bench/homepage/0.0.49-php.json?url&no-inline'
import pyCapture from '../../bench/homepage/0.0.49-python.json?url&no-inline'
import jsPreview from '../../bench/homepage/preview-2026-12-15/javascript.json?url&no-inline'
import phpPreview from '../../bench/homepage/preview-2026-12-15/php.json?url&no-inline'
import pyPreview from '../../bench/homepage/preview-2026-12-15/python.json?url&no-inline'
import startupCapture from '../../bench/homepage/preview-2026-12-15/startup.json?url&no-inline'

const suites = data.latest.runtimes
const downloads = {
  release: { javascript: jsCapture, php: phpCapture, python: pyCapture },
  preview: { javascript: jsPreview, php: phpPreview, python: pyPreview },
}
export type Language = keyof typeof suites
export type ChartSettings = {
  build: keyof typeof downloads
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

export const jsScripts = suites.javascript.rows.length
export const jsWins = suites.javascript.rows.filter(row => row.wall[0] < row.wall[1]).length

export function RuntimeChart({ language, build, params, changeSetting }: ChartSettings & { language: Language }) {
  const preview = build === 'preview'
  const suite = preview ? data.preview.runtimes[language] : suites[language]
  const { engines, rows } = suite
  const startup = preview && language !== 'javascript' ? data.preview.startup[language] : null
  const metric = language === 'javascript' || params.get('measure') === 'wall' ? 'wall' : 'work'
  const baseline = Math.max(1, engines.findIndex(e => e.id === params.get('vs')))
  const workload = params.get('workload')
  const selection = workload && rows.some(r => r.id === workload || (language !== 'php' && r.group === workload)) ? workload : 'all'
  const reference = engines[baseline].name
  const visible = rows.filter(row => selection === 'all' || row.group === selection || row.id === selection)
  const single = visible.length === 1
  // Equal weight per script. A value of 2 means twice the speed of the selected runtime.
  const speeds = engines.map((_, i) => relativeSpeed(visible, metric, baseline, i))
  const scale = Math.max(...speeds)
  const change = (1 / speeds[0] - 1) * 100
  const wins = visible.filter(row => row[metric][0] < row[metric][baseline]).length
  const comparison = change >= 100 ? `${(1 / speeds[0]).toFixed(2)}× as long` :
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
              {engines.slice(1).map(engine => <option key={engine.id} value={engine.id}>{engine.name}</option>)}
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
          {engines.map((engine, index) => (
            <div key={engine.id} className={`speed-row engine-${engine.id}`}>
              <div className="runtime-name"><b>{engine.id === 'zipp' && language !== 'javascript' ? `ZIPP ${language === 'php' ? 'PHP' : 'Python'}` : engine.name}</b><small>{engine.version}</small></div>
              <div className="speed-track" aria-hidden="true"><span style={{ width: `${speeds[index] / scale * 100}%` }} /></div>
              <strong>{speedLabel(speeds[index])}</strong>
            </div>
          ))}
        </div>
        <div className="runtime-summary" aria-live="polite" aria-atomic="true">
          <span>ZIPP vs {reference} · {metric === 'work' ? 'Work time' : 'Whole process'}</span>
          <p className={change < 0 ? 'less-time' : 'more-time'}>{comparison}</p>
          {single ? (
            <div>{formatMs(visible[0][metric][0])} ms for ZIPP and {formatMs(visible[0][metric][baseline])} ms for {reference}.</div>
          ) : (
            <>
              <div>{wins === 0 && visible.every(row => row[metric][0] > row[metric][baseline])
                ? <>{reference} was faster on <strong>all {visible.length}</strong> scripts.</>
                : <>ZIPP was faster on <strong>{wins} of {visible.length}</strong> scripts.</>}</div>
              <div className="win-grid" aria-hidden="true">
                {visible.map(row => <i key={row.id} className={row[metric][0] < row[metric][baseline] ? 'won' : ''} />)}
              </div>
            </>
          )}
          <small>{single ? 'Median time' : 'Geometric mean of median ratios'} · {reference} = 1×</small>
        </div>
      </div>

      <p className="runtime-notes">
        {metric === 'wall' ? 'Whole process includes startup, script execution and exit.' :
          'Work time covers the timed function and any JIT compilation inside it. It excludes process startup.'}
        {' '}{language === 'javascript' && selection === 'all' && <>
          Across the ten main workloads, ZIPP ran at <strong>{speedLabel(relativeSpeed(rows.filter(r => r.group === 'main'), metric, baseline, 0))}</strong> the speed of {reference}.
          The full suite adds three diagnostics, including a property access test that strongly affects the average.
        </>}
        {language === 'php' && <>The PHP CLI runs with <code>php -n</code>, without Xdebug, OPcache or JIT.</>}
        {language === 'python' && 'The ZIPP Python plugin runs 30 microbenchmarks and six larger programs. This comparison excludes Torch.'}
      </p>

      {startup && <div className="startup-check">
        <div><b>Startup check</b><span>Print “ok” and exit · {startup.reps} launches · separate from the suite</span></div>
        <span>ZIPP <b>{formatMs(startup.zipp)} ms</b></span>
        <span>{reference} <b>{formatMs(startup.reference)} ms</b></span>
        <a href={startupCapture} download={`zipp-${suite.date}-startup.json`}>Startup data ↓</a>
      </div>}

      <details className="runtime-details" open={language === 'php'}>
        <summary>Median times in milliseconds</summary>
        <div className="timings-scroll" tabIndex={0} role="region" aria-label="Scroll to compare runtime timings">
          <table>
            <thead><tr><th scope="col">Script</th>{engines.map(engine =>
              <th key={engine.id} scope="col">{engine.name}</th>)}</tr></thead>
            <tbody>{visible.map(row => <tr key={row.id}>
              <th scope="row">{row.name}</th>
              {row[metric].map((value, i) => <td key={engines[i].id}>
                {value === Math.min(...row[metric]) ? <strong>{formatMs(value)}</strong> : formatMs(value)}
              </td>)}
            </tr>)}</tbody>
          </table>
        </div>
        <p>Lower times are faster. The quickest median in each row is in bold.</p>
      </details>
      <div className="runtime-source">
        <span>{dateLabel(suite.date)} · Windows 11 x64 · Ryzen 9 9950X3D · {suite.reps} runs per engine and script · Outputs matched</span>
        <a href={preview ? '/benchmarks/#preview' : '/benchmarks/#runtimes'}>Method and results ↗</a>
        <a href={downloads[build][language]} download={`zipp-${preview ? 'preview-' + suite.date : data.latest.version}-${language}.json`}>Raw timings ↓</a>
      </div>
    </div>
  )
}
