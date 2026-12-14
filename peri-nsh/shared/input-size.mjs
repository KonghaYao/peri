// Keep UI preflight and HTTP admission aligned with Mini's record_user_input
// and ItemView::fit_payload, including the UUID and JSON string escapes.
export function fitsInput(text) {
  const payload = JSON.stringify({ role: 'user', text, inputId: '0'.repeat(36) })
  return new TextEncoder().encode(payload).length <= 1024 * 1024
}
