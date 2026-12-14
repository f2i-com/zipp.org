// Static pages stay readable when scripting or the clipboard is unavailable.
if (navigator.clipboard?.writeText) {
  for (const figure of document.querySelectorAll('figure.code')) {
    const code = figure.querySelector('pre code')
    if (!code) continue
    const heading = figure.querySelector('figcaption') ?? document.createElement('figcaption')
    if (!heading.parentNode) figure.prepend(heading)
    const button = document.createElement('button')
    button.type = 'button'
    button.className = 'copy-code'
    button.textContent = 'Copy code'
    button.setAttribute('aria-live', 'polite')
    let timer
    button.addEventListener('click', async () => {
      clearTimeout(timer)
      try {
        await navigator.clipboard.writeText(code.textContent)
        button.textContent = 'Copied'
      } catch {
        const range = document.createRange()
        range.selectNodeContents(code)
        const selection = window.getSelection()
        selection?.removeAllRanges()
        selection?.addRange(range)
        button.textContent = 'Use Ctrl/Cmd + C'
      }
      timer = setTimeout(() => { button.textContent = 'Copy code' }, 2300)
    })
    heading.append(button)
  }
}

const topics = document.querySelector('.site-topics')
if (topics) {
  document.addEventListener('keydown', event => {
    if (event.key === 'Escape' && topics.open) {
      topics.open = false
      topics.querySelector('summary').focus()
    }
  })
  document.addEventListener('click', event => {
    if (!topics.contains(event.target)) topics.open = false
  })
}
