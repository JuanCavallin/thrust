import type { Host } from './register'
import type { EngineInterface, Timer } from 'claude-code'
import { clean, transcript } from './model'

// Only host-owned pipes. A viewer never acquires a claim or starts a Claude process.
export type Viewer = { close: () => void }
export async function openViewer(
  host: Host,
  bin: string,
  heading: string,
  agentId: string | undefined,
  read: () => string,
  input: (text: string) => Promise<string>,
  closed: () => void,
): Promise<Viewer> {
  const { token } = await host.process.open({ argv: [bin, 'ui', 'viewer'] })
  let stopped = false,
    last = '',
    busy = false,
    timer: Timer | undefined
  const send = async (text: string) => {
    if (!stopped) await host.process.send({ token, text: clean(text, 4000) + '\n' })
  }
  const close = () => {
    if (stopped) return
    stopped = true
    timer?.cancel()
    closed()
    void host.process.close({ token }).catch(() => {})
  }
  const pulse = async () => {
    if (stopped || busy) return
    busy = true
    try {
      const status = read()
      const rows = agentId ? await transcript(host, agentId, 5).catch(() => []) : []
      const data = [status, ...rows].join('\n')
      if (data !== last) {
        const old = last.split('\n')
        for (const row of [status, ...rows]) if (row && !old.includes(row)) await send(row)
        last = data
      }
    } catch {
      close()
    } finally {
      busy = false
    }
  }
  const drain = async () => {
    let buffer = ''
    try {
      while (!stopped) {
        const r = await host.process.read({ token })
        if ('exit' in r) break
        if (!('text' in r) || r.stream !== 'stdout') continue
        buffer += r.text
        if (buffer.length > 65536) break
        const lines = buffer.split('\n')
        buffer = lines.pop() || ''
        for (const line of lines.map(l => l.trimEnd())) {
          if (line === 'ready' && !timer) {
            await send(heading)
            await pulse()
            if (!stopped) timer = host.clock.every(3000, () => void pulse())
          } else if (line.startsWith('input ')) {
            try {
              await send(await input(line.slice(6)))
            } catch (e) {
              await send(String(e))
            }
          }
        }
      }
    } finally {
      close()
    }
  }
  void drain().catch(() => close())
  return { close }
}
