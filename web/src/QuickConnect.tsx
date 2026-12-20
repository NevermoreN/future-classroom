import { useEffect, useRef, useState } from 'react'
import { QRCodeSVG } from 'qrcode.react'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { readJson, trustedApiBase } from './api/client'
import { errorCode, ProtocolFault } from './api/protocol'
import './QuickConnect.css'

export interface ConnectionInfo { schoolName: string; className: string | null; entryUrl: string | null; unavailableReason: string | null }

export function connectionInfo(raw: unknown): ConnectionInfo {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) throw new ProtocolFault()
  const value = raw as Record<string, unknown>
  const fields = ['schemaVersion', 'schoolName', 'className', 'entryUrl', 'unavailableReason']
  if (Object.keys(value).length !== fields.length || Object.keys(value).some(key => !fields.includes(key))) throw new ProtocolFault()
  if (value.schemaVersion !== 1) throw new ProtocolFault()
  const text = (item: unknown, nullable: boolean): item is string | null => item === null ? nullable : typeof item === 'string' && item.length > 0 && item.length <= 512 && !/[\u0000-\u001f\u007f]/u.test(item)
  if (!text(value.schoolName, false) || !text(value.className, true) || !text(value.unavailableReason, true)) throw new ProtocolFault()
  if (value.entryUrl !== null) {
    if (typeof value.entryUrl !== 'string' || value.entryUrl.length > 1024) throw new ProtocolFault()
    let url: URL
    try { url = new URL(value.entryUrl) } catch { throw new ProtocolFault() }
    const host = url.hostname.toLowerCase()
    const v4 = /^(\d{1,3}\.){3}\d{1,3}$/.test(host), v6 = /^\[[0-9a-f:]+\]$/.test(host)
    if (url.protocol !== 'https:' || url.username || url.password || url.search || url.hash || url.pathname !== '/fc/'
      || (!v4 && !v6) || /^(127\.|0\.|169\.254\.)/.test(host) || (v4 && Number(host.split('.')[0]) >= 224)
      || ['[::]', '[::1]'].includes(host) || host.startsWith('[ff') || host.startsWith('[::ffff:')) throw new ProtocolFault()
  } else if (value.unavailableReason === null) throw new ProtocolFault()
  return value as unknown as ConnectionInfo
}

export function ConnectionDetails({ info }: { info: ConnectionInfo }) {
  const entryUrl = info.entryUrl ? `${info.entryUrl}#/rooms` : null
  const [copyNotice, setCopyNotice] = useState('')
  const live = useRef(true)
  useEffect(() => { live.current = true; setCopyNotice(''); return () => { live.current = false } }, [info.entryUrl])
  async function copy() {
    try { await navigator.clipboard.writeText(entryUrl!); if (live.current) setCopyNotice('地址已复制。') }
    catch { if (live.current) setCopyNotice('未能自动复制，请选中下方完整地址后复制。') }
  }
  return <>
    <p className="quick-connect-class"><strong>{info.schoolName}</strong><span>{info.className ?? '尚未绑定班级'}</span></p>
    {entryUrl ? <>
      <div className="quick-connect-qr"><QRCodeSVG value={entryUrl} size={288} marginSize={4} level="M" title="扫码打开班级入口" /></div>
      <p className="quick-connect-kind">班级入口 · 由本教室提供</p>
      <p>扫码后先选择班级，再进入该教室网站。添加到手机桌面后，可从同一个入口查找和切换班级。</p>
      <p className="quick-connect-address"><a href={entryUrl} target="_blank" rel="noopener noreferrer">{entryUrl}</a></p>
      <div className="quick-connect-actions"><Button type="button" onClick={() => { void copy() }}>复制地址</Button><a className="quick-connect-open" href={entryUrl} target="_blank" rel="noopener noreferrer">打开网站</a></div>
      <p role="status">{copyNotice}</p>
      <p className="quick-connect-note">请保持提供入口的电脑在线，手机连接学校网络。自动查找范围受校园网络和 Wi-Fi 隔离设置影响。</p>
    </> : <p className="notice" role="status">{info.unavailableReason} 请管理员完成连接设置，再刷新本页。</p>}
    <section className="quick-connect-trust"><h2>首次使用</h2><ol><li>先请学校管理员提供学校根证书及指纹，按照手机系统说明安装并信任。不要忽略证书警告继续登录。</li><li>打开网站后，可按提示“安装到手机”或“添加到主屏幕”，以后从图标直接打开；也可以稍后安装，先使用网页。</li><li>登录时使用已有用户名和密码。二维码仅包含公开网址，不会自动登录。</li></ol></section>
  </>
}

export default function QuickConnect() {
  const [info, setInfo] = useState<ConnectionInfo | null>(null), [error, setError] = useState('')
  const reload = useRef<(() => void) | null>(null)
  useEffect(() => {
    const lifecycle = new AbortController()
    let timer: ReturnType<typeof setTimeout> | undefined, stopped = false, inFlight = false, failures = 0, request: AbortController | null = null
    const schedule = (delay: number) => { if (timer) clearTimeout(timer); timer = setTimeout(() => { void load() }, delay) }
    async function load() {
      if (stopped || lifecycle.signal.aborted || inFlight) return
      if (document.visibilityState !== 'visible') { if (!stopped) schedule(10000); return }
      inFlight = true
      const current = new AbortController(); request = current
      let timedOut = false
      const timeout = setTimeout(() => { timedOut = true; current.abort() }, 15000)
      try {
        const base = trustedApiBase(import.meta.env.BASE_URL, window.location.href)
        const response = await fetch(new URL('quick-connect', base), { signal: current.signal, credentials: 'omit', cache: 'no-store', redirect: 'error' })
        if (response.status === 503 && errorCode(await readJson(response, current.signal)) === 'STARTING') {
          if (!current.signal.aborted && !lifecycle.signal.aborted) { setInfo(null); setError('未来教室正在启动，就绪后会自动显示连接信息。') }
          failures = 0
          return
        }
        if (!response.ok) throw new Error('连接信息尚未就绪，请稍后刷新。')
        const next = connectionInfo(await readJson(response, current.signal))
        if (!current.signal.aborted && !lifecycle.signal.aborted) { setInfo(next); setError(''); failures = 0 }
      } catch { if (!lifecycle.signal.aborted) { failures++; setInfo(null); setError(timedOut ? '连接超时，正在稍后重试。' : '暂时无法读取连接信息。请在教室电脑上通过托盘“快捷连接”打开，并稍后刷新。') } }
      finally {
        clearTimeout(timeout)
        if (request === current) request = null
        inFlight = false
        if (!stopped && !lifecycle.signal.aborted) schedule(document.visibilityState === 'visible' ? Math.min(30000, 5000 * 2 ** Math.min(failures, 3)) : 10000)
      }
    }
    const wake = () => { if (document.visibilityState === 'visible') { failures = 0; schedule(0) } }
    reload.current = wake
    document.addEventListener('visibilitychange', wake); window.addEventListener('focus', wake)
    void load()
    return () => { stopped = true; if (timer) clearTimeout(timer); document.removeEventListener('visibilitychange', wake); window.removeEventListener('focus', wake); lifecycle.abort(); request?.abort(); reload.current = null }
  }, [])
  return <main id="main-content" className="quick-connect-page"><Card className="quick-connect-card"><CardHeader><CardTitle>快捷连接</CardTitle><CardDescription>老师扫码即可打开教室网站，无需手动输入地址。</CardDescription></CardHeader><CardContent>
    {info ? <ConnectionDetails info={info} /> : <p role="status">{error || '正在读取可用入口…'}</p>}
    <Button type="button" variant="outline" onClick={() => reload.current?.()}>刷新连接信息</Button>
  </CardContent></Card></main>
}
