// A click on a link that asks for a new window opens the system's browser.
window.addEventListener('click', (event) => {
  if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.altKey) return
  const link = event.composedPath().find((node) => node instanceof Element && node.localName === 'a')
  if (!link || !link.href) return
  const base = link.ownerDocument.querySelector('base[target]')
  const target = link.getAttribute('target') || (base && base.getAttribute('target'))
  if (target !== '_blank' && !event.ctrlKey && !event.shiftKey) return
  const url = new URL(link.href)
  if (!['http:', 'https:', 'mailto:', 'tel:'].includes(url.protocol)) return
  event.preventDefault()
  window.__TAURI_INTERNALS__.invoke('plugin:opener|open_url', { url: url.href })
})
