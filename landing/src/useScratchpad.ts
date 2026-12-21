import { useEffect, useRef, useState } from 'react'

const PLAYGROUND_BOOT_TIMEOUT_MS = 15_000
const PLAYGROUND_RUN_TIMEOUT_MS = 6_000

type PlaygroundStatus = 'idle' | 'loading' | 'running' | 'success' | 'error' | 'timeout'

type PlaygroundWorkerMessage =
  | { type: 'started'; runId: number }
  | { type: 'result'; runId: number; output: string[]; elapsedMs: number }
  | { type: 'error'; runId: number; message: string }

export function useScratchpad(source: string, exampleId?: string) {
  const [output, setOutput] = useState('Run the sample to see console output from Zipp WASM.')
  const [status, setStatus] = useState<PlaygroundStatus>('idle')
  const [elapsedMs, setElapsedMs] = useState<number | null>(null)
  const workerRef = useRef<Worker | null>(null)
  const timerRef = useRef<number | undefined>(undefined)
  const runIdRef = useRef(0)
  // A Worker that has already loaded the module and executed some JavaScript, so
  // the WebAssembly functions a run needs are compiled before the click rather
  // than during it. It is handed to the next run and immediately replaced — a run
  // still gets a Worker of its own, so terminating one on a deadline still
  // discards everything that run touched.
  const spareRef = useRef<Worker | null>(null)
  const spareReadyRef = useRef(false)

  const packageBase = () => new URL(`${import.meta.env.BASE_URL}wasm/`, document.baseURI)

  // This scratchpad loads the engine's internal packaging: the wasm-bindgen glue
  // and the module as two files in public/wasm, extracted from the release's
  // zipp-0.0.51-javascript.wasm (`package.mjs extract`) and driven by
  // playground.worker.ts. Pages that embed ZIPP use the public path instead,
  // zipp.mjs plus that one .wasm, which the Embed section (EmbedSection.tsx)
  // shows and /sandbox/playground/ runs. tests/adventure.test.mjs exercises this
  // pair, tests/embed.test.mjs the public one.
  //
  // The glue and the .wasm are hash-matched halves of one artifact; a cache that
  // serves a new .wasm beside an older glue fails instantiation with "function
  // import requires a callable". Neither filename is fingerprinted (they are
  // copied verbatim out of public/), so the build id is what keeps the pair
  // together — it changes whenever either file does.
  const wasmUrls = () => {
    const base = packageBase()
    const v = `?v=${__ZIPP_WASM_BUILD__}`
    return {
      moduleUrl: new URL(`zipp_wasm.js${v}`, base).href,
      wasmUrl: new URL(`zipp_wasm_bg.wasm${v}`, base).href,
    }
  }

  const stopWorker = () => {
    window.clearTimeout(timerRef.current)
    timerRef.current = undefined
    workerRef.current?.terminate()
    workerRef.current = null
  }

  const discardSpare = () => {
    spareRef.current?.terminate()
    spareRef.current = null
    spareReadyRef.current = false
  }

  // V8 compiles this module's WebAssembly lazily, on first call of each function,
  // which measured ~40 ms against ~1.2 ms for the sample's actual work. Paying it
  // on an idle Worker ahead of time is the whole difference.
  const prewarm = () => {
    if (spareRef.current) return
    const worker = new Worker(new URL('./playground.worker.ts', import.meta.url), { type: 'module' })
    spareRef.current = worker
    spareReadyRef.current = false
    worker.onmessage = (event: MessageEvent<{ type?: string }>) => {
      if (event.data?.type === 'warmed') spareReadyRef.current = true
      // A warm-up that fails is not an error the reader should see: the run path
      // loads the module itself and will surface anything real.
      else if (event.data?.type === 'warm-failed') discardSpare()
    }
    worker.onerror = () => discardSpare()
    worker.postMessage({ type: 'warm', ...wasmUrls() })
  }

  // Only the longer scratchpad sessions keep a spare Worker.
  const warmOnIntent = () => prewarm()

  useEffect(() => () => {
    stopWorker()
    discardSpare()
  }, [])

  const armTimeout = (runId: number, delay: number, phase: 'boot' | 'run') => {
    window.clearTimeout(timerRef.current)
    timerRef.current = window.setTimeout(() => {
      if (runId !== runIdRef.current) return
      stopWorker()
      setStatus(phase === 'boot' ? 'error' : 'timeout')
      setElapsedMs(null)
      setOutput(phase === 'boot'
        ? 'Zipp WASM did not finish loading. Check the connection and try again.'
        : `Execution stopped after ${(PLAYGROUND_RUN_TIMEOUT_MS / 1000).toFixed(1)} seconds. The Worker was discarded.`)
    }, delay)
  }

  const runSource = () => {
    stopWorker()
    const runId = ++runIdRef.current

    // Take the pre-warmed Worker if there is one, then start warming its
    // replacement straight away so a second Run is as quick as the first.
    const warmed = spareReadyRef.current
    const worker = spareRef.current ?? new Worker(new URL('./playground.worker.ts', import.meta.url), { type: 'module' })
    spareRef.current = null
    spareReadyRef.current = false

    workerRef.current = worker
    setStatus('loading')
    setElapsedMs(null)
    setOutput(warmed ? 'Running in an isolated Worker…' : 'Loading the browser-safe Zipp runtime…')
    armTimeout(runId, warmed ? PLAYGROUND_RUN_TIMEOUT_MS : PLAYGROUND_BOOT_TIMEOUT_MS, warmed ? 'run' : 'boot')

    worker.onmessage = (event: MessageEvent<PlaygroundWorkerMessage>) => {
      const message = event.data
      if (message.runId !== runIdRef.current) return

      if (message.type === 'started') {
        setStatus('running')
        setOutput('Running in an isolated Worker…')
        armTimeout(runId, PLAYGROUND_RUN_TIMEOUT_MS, 'run')
        return
      }

      stopWorker()
      if (message.type === 'result') {
        setStatus('success')
        setElapsedMs(message.elapsedMs)
        setOutput(message.output.length > 0 ? message.output.join('\n') : '(script completed with no console output)')
      } else {
        setStatus('error')
        setElapsedMs(null)
        setOutput(message.message)
      }
    }

    worker.onerror = (event) => {
      if (runId !== runIdRef.current) return
      stopWorker()
      setStatus('error')
      setElapsedMs(null)
      setOutput(event.message || 'The Zipp Worker could not start.')
    }

    const storySeed = exampleId === 'adventure' ? crypto.getRandomValues(new Uint32Array(1))[0] : undefined
    worker.postMessage({ type: 'run', runId, source, storySeed, ...wasmUrls() })

    if (exampleId) prewarm()
  }

  const statusLabel = {
    idle: 'ready',
    loading: 'loading WASM',
    running: 'running',
    success: elapsedMs === null ? 'complete' : `complete · ${elapsedMs.toFixed(1)} ms`,
    error: 'error',
    timeout: 'stopped',
  }[status]

  const reset = () => {
    ++runIdRef.current
    stopWorker()
    setStatus('idle')
    setElapsedMs(null)
    setOutput('Run the sample to see console output from ZIPP WASM.')
  }

  return { output, status, statusLabel, runSource, reset, warmOnIntent }
}
