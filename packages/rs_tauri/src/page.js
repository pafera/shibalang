// Runs before the scripts of each page in the main frame. It gives the page
// what `@tauri-apps/api` calls, over requests to `ipc://localhost`.
(() => {
  // A foreign page in the window gets nothing.
  if (location.protocol !== 'tauri:') return
  const fixed = (on, name, value) => Object.defineProperty(on, name, { value })
  const callbacks = new Map()
  const internals = {}

  const register = (callback, once = false) => {
    const id = crypto.getRandomValues(new Uint32Array(1))[0]
    callbacks.set(id, (data) => {
      if (once) callbacks.delete(id)
      return callback && callback(data)
    })
    return id
  }

  // A type of the page can say how it is sent.
  const toIpc = '__TAURI_TO_IPC_KEY__'
  const plain = (_key, value) => {
    if (value instanceof Map) return Object.fromEntries(value.entries())
    if (value instanceof Uint8Array) return Array.from(value)
    if (value instanceof ArrayBuffer) return Array.from(new Uint8Array(value))
    if (typeof value === 'object' && value !== null && toIpc in value) return value[toIpc]()
    return value
  }

  const post = async (command, payload, options) => {
    const headers = new Headers((options && options.headers) || {})
    let body
    if (payload instanceof ArrayBuffer || ArrayBuffer.isView(payload)) {
      headers.set('Content-Type', 'application/octet-stream')
      body = payload
    } else if (Array.isArray(payload)) {
      headers.set('Content-Type', 'application/octet-stream')
      body = new Uint8Array(payload)
    } else {
      headers.set('Content-Type', 'application/json')
      body = JSON.stringify(payload, plain)
    }
    const url = internals.convertFileSrc(command, 'ipc')
    const answer = await fetch(url, { method: 'POST', body, headers })
    const kind = (answer.headers.get('content-type') || '').split(',')[0]
    const value = kind === 'application/json' ? await answer.json() : await answer.text()
    if (answer.headers.get('tauri-response') !== 'ok') throw value
    return value
  }

  fixed(internals, 'metadata', {
    currentWindow: { label: __LABEL__ },
    currentWebview: { windowLabel: __LABEL__, label: __LABEL__ }
  })
  fixed(internals, 'plugins', {})
  fixed(internals, 'callbacks', callbacks)
  fixed(internals, 'transformCallback', register)
  fixed(internals, 'unregisterCallback', (id) => callbacks.delete(id))
  fixed(internals, 'runCallback', (id, data) => {
    const callback = callbacks.get(id)
    if (callback) callback(data)
  })
  fixed(internals, 'convertFileSrc', (path, protocol = 'asset') =>
    `${protocol}://localhost/${encodeURIComponent(path)}`)
  fixed(internals, 'invoke', (command, payload = {}, options) => post(command, payload, options))

  // The listeners by event and id. The program calls `emit` with the ids of
  // those that an event is for.
  const events = new Map()
  const events_of = (event) => {
    if (!events.has(event)) events.set(event, new Map())
    return events.get(event)
  }
  const unlisten = (event, id) => {
    const handler = events_of(event).get(id)
    events_of(event).delete(id)
    if (handler !== undefined) callbacks.delete(handler)
  }
  fixed(window, '__SHIBA_EVENTS__', Object.freeze({
    listen: (event, id, handler) => { events_of(event).set(id, handler) },
    emit: (event, payload, ids) => {
      for (const id of ids) {
        const handler = events_of(event).get(id)
        if (handler !== undefined) internals.runCallback(handler, { event, payload, id })
      }
    }
  }))
  fixed(window, '__TAURI_EVENT_PLUGIN_INTERNALS__', { unregisterListener: unlisten })
  fixed(window, '__TAURI_INTERNALS__', internals)
  fixed(window, 'isTauri', true)
})()
