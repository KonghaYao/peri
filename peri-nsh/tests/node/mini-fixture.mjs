import { createServer } from 'node:http'
import { once } from 'node:events'

export const miniKey = 'local-key-not-for-the-client'

export async function miniServer(t, route) {
  const server = createServer(route)
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  t.after(() => {
    server.closeAllConnections()
    server.close()
  })
  return {
    PERI_NSH_MINI_URL: 'http://127.0.0.1:' + server.address().port,
    PERI_SWARM_API_KEY: miniKey,
  }
}
