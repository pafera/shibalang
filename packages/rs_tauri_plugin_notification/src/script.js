// `new Notification(..)` of the page shows the program's own message.
let known = 'default'
const call = (command, args) => window.__TAURI_INTERNALS__.invoke('plugin:notification|' + command, args)
const learn = (permission) => { known = permission; return permission }
window.Notification = function (title, options) {
  call('notify', { options: Object.assign({}, options, { title }) }).catch(() => {})
}
window.Notification.requestPermission = () => call('request_permission').then(learn)
Object.defineProperty(window.Notification, 'permission', { enumerable: true, get: () => known })
call('is_permission_granted').then((granted) => learn(granted ? 'granted' : 'denied'), () => {})
