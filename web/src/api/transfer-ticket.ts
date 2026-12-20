import { secret } from './protocol'

const ticketKey = 'future-classroom.account-transfer.v1'
export const transferTicketEvent = 'future-classroom-transfer-ticket'

export function loadTransferTicket(): string | undefined {
  try { return secret(sessionStorage.getItem(ticketKey)) } catch { return undefined }
}
export function hasTransferTicket(): boolean { return loadTransferTicket() !== undefined }
export function clearTransferTicket() {
  try { sessionStorage.removeItem(ticketKey) } catch { /* Current component still releases its in-memory result. */ }
  window.dispatchEvent(new Event(transferTicketEvent))
}
export function saveTransferTicket(ticket: string) {
  try { sessionStorage.setItem(ticketKey, ticket) } catch { return }
  window.dispatchEvent(new Event(transferTicketEvent))
}
