import { describe, expect, it } from 'vitest'
import { isTextReply } from '../lib/terminal-input.ts'

const ESC = '\u001b'

describe('answers the terminal writes by itself', () => {
  it('holds back every answer that carries text', () => {
    for (const reply of [`${ESC}]10;rgb:0000/0000/0000${ESC}\\`, `${ESC}P1$r0m${ESC}\\`, `${ESC}_text${ESC}\\`, `${ESC}^text${ESC}\\`]) {
      expect(isTextReply(reply)).toBe(true)
    }
  })

  it('lets typing, keys, pastes and the place of the cursor through', () => {
    for (const typed of ['ls\r', 'P', ']', ESC, `${ESC}[A`, `${ESC}OP`, `${ESC}[12;40R`, `${ESC}[200~text${ESC}[201~`]) {
      expect(isTextReply(typed)).toBe(false)
    }
  })
})
