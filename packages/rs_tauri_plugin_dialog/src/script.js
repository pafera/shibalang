// The page's own message boxes are messages of the program.
{
  const show = (message, buttons) =>
    window.__TAURI_INTERNALS__.invoke('plugin:dialog|message', { message: String(message), buttons })
  window.alert = (message) => { show(message) }
  window.confirm = async (message) => (await show(message, 'OkCancel')) === 'Ok'
}
