// The task's command line on top of Node, to check the grader against a real engine:
// `grade.py grade --zip Z --out O --engine node --experimental-vm-modules reference.mjs`
import fs from 'node:fs'
import path from 'node:path'
import { pathToFileURL } from 'node:url'
import vm from 'node:vm'

const modules = new Map()
const fail = (error, code) => {
  const object = error !== null && ['object', 'function'].includes(typeof error)
  fs.writeSync(2, `Uncaught ${object ? error.constructor?.name : typeof error}: ${String(error?.message)}\n`)
  process.exit(code)
}
const load = (file, type) => {
  const key = `${type} ${file}`
  if (!modules.has(key)) {
    const text = fs.readFileSync(file, 'utf8')
    const value = type === 'json' ? JSON.parse(text) : undefined
    modules.set(key, type === 'json'
      ? new vm.SyntheticModule(['default'], function () { this.setExport('default', value) }, { identifier: file })
      : new vm.SourceTextModule(text, {
          identifier: file,
          importModuleDynamically: dynamic(file),
          initializeImportMeta: (meta) => { meta.url = pathToFileURL(file).href },
        }))
  }
  return modules.get(key)
}
const link = (name, from, extra) => load(path.resolve(path.dirname(from.identifier), name), extra?.attributes?.type)
const dynamic = (file) => async (name, _from, attributes) => {
  const module = load(path.resolve(path.dirname(file), name), attributes?.type)
  if (module.status === 'unlinked') await module.link(link)
  await module.evaluate()
  return module
}
globalThis.print = (value) => fs.writeSync(1, `${String(value)}\n`)
globalThis.$262 = {
  global: globalThis,
  gc() {},
  detachArrayBuffer: (buffer) => { structuredClone(buffer, { transfer: [buffer] }); return null },
  evalScript: (text) => new vm.Script(text).runInThisContext(),
}
process.on('unhandledRejection', () => {})
const args = process.argv.slice(2)
while (args.length) {
  const asModule = args[0] === '--module' && args.shift()
  const file = path.resolve(args.shift())
  let ready
  try {
    if (asModule) {
      ready = load(file)
      await ready.link(link)
    } else {
      ready = new vm.Script(fs.readFileSync(file, 'utf8'), { filename: file, importModuleDynamically: dynamic(file) })
    }
  } catch (error) { fail(error, 2) }
  try {
    if (asModule) await ready.evaluate()
    else ready.runInThisContext()
  } catch (error) { fail(error, 1) }
  for (let i = 0; i < 5; i++) await new Promise((done) => setTimeout(done, 1))
}
process.exit(0)
