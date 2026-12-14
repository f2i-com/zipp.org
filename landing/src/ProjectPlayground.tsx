import { useEffect, useRef, useState } from 'react'
import { EMBED_RELEASE } from './embed-data.mjs'

const PLAYGROUND_URL = '/playground/'

/**
 * The folder playground, framed from /playground/. That page starts its engine
 * Worker as soon as it loads, and the Worker fetches the JavaScript + Python
 * engine, so the frame is created on intent
 * rather than on page load: when the reader points at, touches or tabs into
 * this section, keeps it in view for a moment, follows a #playground link, or
 * presses the button. `loading="lazy"` was not enough: Chromium's lazy-frame
 * distance is large enough to load it for a visitor who never scrolls.
 */
export function ProjectPlayground() {
  const holderRef = useRef<HTMLDivElement | null>(null)
  const frameRef = useRef<HTMLIFrameElement | null>(null)
  const [wanted, setWanted] = useState(false)
  const [focusFrame, setFocusFrame] = useState(false)
  const want = () => setWanted(true)

  useEffect(() => {
    if (wanted) return
    const fromHash = () => window.location.hash === '#playground'
    if (fromHash()) {
      setWanted(true)
      return
    }
    const onHash = () => { if (fromHash()) setWanted(true) }
    window.addEventListener('hashchange', onHash)
    // Scrolled to and kept in view: a third of the frame for 600 ms.
    let dwell: number | undefined
    const observer = typeof IntersectionObserver === 'undefined' ? null : new IntersectionObserver((entries) => {
      window.clearTimeout(dwell)
      if (entries.some((entry) => entry.isIntersecting)) dwell = window.setTimeout(() => setWanted(true), 600)
    }, { threshold: 0.33 })
    if (holderRef.current) observer?.observe(holderRef.current)
    return () => {
      window.removeEventListener('hashchange', onHash)
      observer?.disconnect()
      window.clearTimeout(dwell)
    }
  }, [wanted])

  // The button that asked for the frame disappears with it; hand focus on.
  useEffect(() => {
    if (wanted && focusFrame) frameRef.current?.focus()
  }, [wanted, focusFrame])

  return (
    <section className="project-playground section-wrap" id="playground" aria-labelledby="project-playground-title"
      onPointerEnter={want} onTouchStart={want}
      onFocus={(event) => {
        // Focus that lands on the standby button (Shift+Tab from below) moves into the frame.
        if (holderRef.current?.contains(event.target)) setFocusFrame(true)
        want()
      }}>
      <div className="project-playground-heading">
        <div><p className="section-kicker">Playground · ZIPP v{EMBED_RELEASE}</p><h2 id="project-playground-title">Try a sample.<br />Bring a whole folder.</h2></div>
        <p>Run Python, JavaScript, PHP or Rust in your browser. Open <strong>Samples</strong> and search for
          <strong>maze</strong> to solve a puzzle in Python. Edit <code>maze.txt</code>, move a wall and press
          <strong>Run</strong> to see the route change. Your files stay on this device.</p>
      </div>
      <div className="project-playground-links">
        <a className="button button-primary" href={PLAYGROUND_URL} target="_blank" rel="noreferrer">Open full playground ↗</a>
        <a href="https://github.com/f2i-com/zipp.org/blob/main/crates/zipp-wasm/playground/README.md" target="_blank" rel="noreferrer">Examples &amp; API guide ↗</a>
        <span>Try “rosette”, “Base64”, “restock” or “compression” in Samples.</span>
      </div>
      {wanted ? (
        <iframe ref={frameRef} className="project-playground-frame" src={PLAYGROUND_URL} title="ZIPP folder playground for Python, PHP 8, Rust, JavaScript and browser GPU" />
      ) : (
        <div ref={holderRef} className="project-playground-frame project-playground-standby">
          <p><strong>The playground loads on demand.</strong> Scroll here to start the JavaScript and Python engine.
            The PHP and Rust engines download on their first run.</p>
          <button type="button" className="button button-secondary" onClick={() => { setFocusFrame(true); want() }}>Load the playground here</button>
        </div>
      )}
      <p className="project-playground-note">Programs run in isolated WebAssembly Workers with time limits.
        Search for <strong>Torch</strong> to train a small model or run inference. The console shows which GPU or CPU backend your browser uses.</p>
    </section>
  )
}
