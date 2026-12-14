export class HttpError extends Error {
  constructor(status, message, code, options) {
    super(message, options)
    this.status = status
    this.code = code
  }
}

export function messageOf(error) {
  return String(error?.message || 'Peri 请求失败')
    .replace(/Bearer\s+\S+/gi, 'Bearer [redacted]')
    .slice(0, 1024)
}

// Only expose error codes with a defined client recovery path.
export function errorBody(error) {
  const result = { error: messageOf(error) }
  if (['PERI_SCOPE', 'PERI_SESSION', 'INPUT_REJECTED', 'TURN_FAILED'].includes(error?.code)) result.code = error.code
  return result
}
