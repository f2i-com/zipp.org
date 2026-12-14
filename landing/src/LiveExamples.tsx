import { useState } from 'react'
import { introSamples } from './introSamples'
import { useScratchpad } from './useScratchpad'

function Highlight({ line }: { line: string }) {
  const tokens = line.split(/("[^"]*"|\/\[a-z\]\+\/g|\b(?:const|let|for|return|function|new)\b|\b(?:Math|console|Set|Array|Uint8Array)\b|\b\d+(?:\.\d+)?\b|\b\w+(?=\())/g)
  return tokens.map((token, index) => {
    if (index % 2 === 0) return token
    const kind = /^["/]/.test(token) ? 'string' : /^\d/.test(token) ? 'number'
      : /^(const|let|for|return|function|new)$/.test(token) ? 'keyword' : 'name'
    return <span className={kind} key={index}>{token}</span>
  })
}

function SampleEditor({ sample, source, setSource }: {
  sample: typeof introSamples[number]
  source: string
  setSource: (source: string) => void
}) {
  const [editing, setEditing] = useState(false)
  const { status, statusLabel, runSource, reset, output } = useScratchpad(source)
  const busy = status === 'running' || status === 'loading'
  const idle = status === 'idle'
  const modified = source !== sample.source
  return (
    <>
      <div className="console-body">
        {editing ? (
          <textarea
            aria-label="Edit JavaScript" autoFocus spellCheck={false} value={source}
            onChange={e => { reset(); setSource(e.target.value) }}
            onKeyDown={e => {
              if (e.key === 'Escape') setEditing(false)
              if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); runSource() }
            }}
          />
        ) : (
          <pre tabIndex={0} aria-label="JavaScript source">{source.split('\n').map((line, i) =>
            <code key={i}><span aria-hidden="true">{i + 1}</span><Highlight line={line} />{'\n'}</code>
          )}</pre>
        )}
      </div>
      <div className="console-controls">
        <button className="demo-run" type="button" onClick={runSource} disabled={busy}>
          <svg viewBox="0 0 14 14" width="13" height="13" aria-hidden="true"><path d="M2 1l10 6-10 6z" fill="currentColor" /></svg>
          {busy ? 'Running…' : 'Run code'}
        </button>
        <button type="button" onClick={() => setEditing(!editing)}>{editing ? 'Done' : 'Edit'}</button>
        {modified && <button type="button" onClick={() => { reset(); setSource(sample.source) }}>Reset</button>}
        <span>JS · WASM</span>
      </div>
      <div className="console-result" role="status">
        <div>{idle && !modified ? 'Expected output' : 'Console'}{!idle && <span>{statusLabel}</span>}</div>
        <pre className={status === 'error' || status === 'timeout' ? 'failed' : ''}>{idle ? modified ? 'Run your changes to see the output.' : sample.preview : output}</pre>
      </div>
    </>
  )
}

export function LiveExamples() {
  const [selected, setSelected] = useState(introSamples[0])
  const [drafts, setDrafts] = useState<Record<string, string>>({})
  return (
    <aside className="live-examples" aria-label="Try JavaScript in ZIPP">
      <div className="console-files" role="group" aria-label="Choose a JavaScript sample">
        <span className="console-lights" aria-hidden="true"><i /><i /><i /></span>
        {introSamples.map(sample =>
          <button type="button" key={sample.id} aria-pressed={sample === selected} onClick={() => setSelected(sample)}>
            {sample.id}.js
          </button>
        )}
      </div>
      <SampleEditor
        key={selected.id}
        sample={selected}
        source={drafts[selected.id] ?? selected.source}
        setSource={source => setDrafts(previous => ({ ...previous, [selected.id]: source }))}
      />
    </aside>
  )
}
