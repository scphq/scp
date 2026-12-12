import type { Socket } from "node:net"

export interface ConnHandlers<T> {
  data(conn: Conn<T>, chunk: Buffer): void
  drain(conn: Conn<T>): void
  /** bytes the broker still has queued behind the socket */
  pending?(conn: Conn<T>): number
  eof?(conn: Conn<T>): void
  finishing?(conn: Conn<T>): void
  close(conn: Conn<T>, error?: Error): void
}

/** how long an ended connection may take to drain and close */
const END_GRACE_MS = 2000

/** a unix socket connection with per-connection state, writing through LineWriter's partial-write contract */
export class Conn<T> {
  private ending = false
  private finishing?: Promise<void>

  constructor(
    readonly socket: Socket,
    public data: T,
    private readonly handlers: ConnHandlers<T>,
  ) {
    socket.on("data", (chunk: Buffer) => {
      if (!this.finishing) handlers.data(this, chunk)
    })
    socket.on("drain", () => {
      handlers.drain(this)
      this.endIfDrained()
    })
    socket.on("end", () => {
      if (!this.finishing && !socket.destroyed) handlers.eof?.(this)
    })
    socket.on("error", (error) => handlers.close(this, error))
    socket.on("close", () => handlers.close(this))
  }

  /** bytes the socket took but has not sent yet */
  get unsent(): number {
    return this.socket.writableLength
  }

  get isFinishing(): boolean {
    return this.finishing !== undefined
  }

  /** takes all of `bytes`, or none while the socket waits to drain */
  write(bytes: Uint8Array): number {
    if (this.ending || this.socket.destroyed || this.socket.writableNeedDrain) return 0
    this.socket.write(bytes)
    return bytes.length
  }

  end(): void {
    void this.finish()
  }

  private endIfDrained(): void {
    if (!this.finishing || this.ending || this.socket.destroyed || this.handlers.pending?.(this)) return
    this.ending = true
    this.socket.end()
  }

  /** All ends share one deadline. A stop waits until the kernel has every byte or the peer is cut. */
  finish(): Promise<void> {
    if (this.finishing) return this.finishing
    const socket = this.socket
    if (socket.destroyed || socket.writableFinished) return Promise.resolve()
    this.finishing = new Promise((resolve) => {
      const timer = setTimeout(() => {
        socket.destroy()
        resolve()
      }, END_GRACE_MS)
      socket.once("finish", resolve)
      socket.once("close", () => {
        clearTimeout(timer)
        socket.off("finish", resolve)
        resolve()
      })
    })
    this.handlers.finishing?.(this)
    socket.resume()
    if (this.handlers.pending?.(this)) this.handlers.drain(this)
    this.endIfDrained()
    return this.finishing
  }

  pause(): void {
    if (!this.finishing) this.socket.pause()
  }

  resume(): void {
    this.socket.resume()
  }
}
