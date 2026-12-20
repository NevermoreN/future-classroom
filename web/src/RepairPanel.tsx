import { useEffect, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { Section, Toggle } from './AdminForms'
import { GraduationCap, RefreshCw, ShieldCheck } from './components/icons'
import { trustedApiBase, ApiError, isAborted } from './api/client'
import { RepairHttpApi, beginRepairSession, forgetRepair, type RepairBoot, type RepairCredential, type RepairPhase, type RepairStatus } from './api/repair-client'
const labels: Record<RepairPhase, string> = { INITIALIZING: '正在准备修复入口', READY: '可以读取影响范围', REVIEW_READY: '等待核对清除范围', PREPARING: '正在准备重新初始化', DRAINING: '正在停止旧资源', COMMITTING: '正在提交初始化，请勿中断', RETAINED: '现场已保留，请重新启动核对', FINISHED: '修复流程已结束', CANCELLED: '已取消并清理准备资料', FAILED: '修复未完成' }
export default function RepairPanel({ boot }: { boot: RepairBoot }) {
  const [api] = useState(() => new RepairHttpApi(trustedApiBase(import.meta.env.BASE_URL, window.location.href))), [status, setStatus] = useState<RepairStatus | null>(null), [busy, setBusy] = useState(false), [notice, setNotice] = useState('正在确认这次本机修复授权…'), [scopeRead, setScopeRead] = useState(false), [deletion, setDeletion] = useState(false), [identity, setIdentity] = useState(false), [closed, setClosed] = useState(false), [ready, setReady] = useState(false)
  const credential = useRef<RepairCredential | undefined>(undefined), current = useRef<RepairStatus | null>(null), operation = useRef<AbortController | null>(null), live = useRef(true), locked = useRef(false)
  function accept(next: RepairStatus) { if (current.current?.sequence !== next.sequence || current.current?.phase !== next.phase) { setScopeRead(false); setDeletion(false); setIdentity(false) } current.current = next; setStatus(next) }
  function failure(error: unknown, mutation = false) { if (isAborted(error)) return; setNotice(error instanceof ApiError && [401, 403].includes(error.status) ? '本次修复授权不可用。请从这台电脑重新启动修复入口。' : mutation ? '修复操作结果尚未确认。请读取当前进度，不会自动重复提交。' : error instanceof Error ? error.message : '暂时无法读取修复进度。') }
  async function read(explicit = true) {
    if (!credential.current || closed || locked.current) return
    // Polling must never cancel a slower read. An explicit button click may
    // replace the current read, while the identity check in finally prevents
    // the older request from clearing the newer operation.
    if (!explicit && operation.current) return
    if (explicit) operation.current?.abort()
    const controller = new AbortController()
    operation.current = controller
    try {
      const value = await api.read(credential.current, controller.signal)
      if (live.current && operation.current === controller) { accept(value); if (explicit) setNotice('已读取当前修复状态。') }
    } catch (error) { if (live.current && operation.current === controller) failure(error) }
    finally { if (operation.current === controller) operation.current = null }
  }
  useEffect(() => { live.current = true; const lifecycle = new AbortController(); void beginRepairSession(api, boot, lifecycle.signal).then(value => { if (live.current) { credential.current = value; setReady(true); setNotice('修复入口已确认，请先读取影响范围。'); void read(false) } }).catch(error => { if (live.current) failure(error) }); return () => { live.current = false; lifecycle.abort(); operation.current?.abort() } }, [api, boot])
  useEffect(() => {
    if (!ready || closed) return
    let timer: number | undefined
    let stopped = false
    const terminal = () => ['FINISHED', 'CANCELLED', 'FAILED', 'RETAINED'].includes(current.current?.phase ?? '')
    const schedule = (delay: number) => { if (!stopped) { if (timer) window.clearTimeout(timer); timer = window.setTimeout(run, delay) } }
    const run = async () => {
      if (stopped) return
      if (document.visibilityState !== 'visible') { schedule(5000); return }
      if (terminal()) return
      await read(false)
      if (!terminal()) schedule(document.visibilityState === 'visible' ? 2000 : 5000)
    }
    const wake = () => { if (document.visibilityState === 'visible' && !terminal()) { if (timer) window.clearTimeout(timer); schedule(0) } }
    document.addEventListener('visibilitychange', wake)
    schedule(0)
    return () => { stopped = true; if (timer) window.clearTimeout(timer); document.removeEventListener('visibilitychange', wake) }
  }, [ready, closed])
  async function action(name: 'review' | 'confirm' | 'cancel' | 'exit') {
    if (!credential.current || locked.current || closed) return
    const controller = new AbortController(); operation.current?.abort(); operation.current = controller; locked.current = true; setBusy(true); setNotice('正在提交本次修复操作…')
    try { const value = await api.act(credential.current, name, name === 'confirm' ? status?.sequence : undefined, controller.signal); if (live.current && operation.current === controller) { accept(value); setNotice('已读取修复流程的当前状态。'); if (name === 'exit') { operation.current?.abort(); credential.current = undefined; forgetRepair(); setClosed(true); setNotice('修复入口已关闭，请关闭本页。需要时可从桌面或开始菜单启动未来教室。') } } }
    catch (error) { if (live.current && operation.current === controller) failure(error, true) }
    finally { if (operation.current === controller) { operation.current = null; locked.current = false; if (live.current) setBusy(false) } }
  }
  const canExit = !status || ['READY', 'REVIEW_READY', 'FINISHED', 'CANCELLED', 'FAILED', 'RETAINED'].includes(status.phase)
  return <div className="app-shell"><header className="site-header"><div className="brand"><span className="brand-icon"><GraduationCap size={25} /></span><span>未来教室<small>本机修复</small></span></div><span className="workspace-label">由本机修复入口启动</span></header><main id="main-content" className="workspace"><Section title="本机重新初始化" description="此入口用于无法使用原账号时处理当前安装，仅能执行本次修复，不能进入管理后台。"><p role="status" className="notice">{notice}</p>{status && <><div className="maintenance-phase"><ShieldCheck size={24} /><strong>{labels[status.phase]}</strong></div>{status.error && <p role="alert" className="notice">{status.error}</p>}{status.cancellationRequested && status.phase !== 'CANCELLED' && <p>已请求取消，等待服务端完成清理。</p>}{status.phase === 'COMMITTING' && <p>正在执行不可取消的资料切换，请不要关闭程序或断电。</p>}{status.phase === 'FINISHED' && status.succeeded === true && <p>重新初始化已完成。退出修复后，从桌面或开始菜单启动未来教室，重新建立学校与管理员。</p>}{status.phase === 'RETAINED' && <p>本次操作保留了现场资料，请保留文件并重新启动核对，页面不会将其显示为修复成功。</p>}</>}<div className="admin-action-row"><Button type="button" variant="outline" disabled={!ready || busy || closed} onClick={() => { void read() }}><RefreshCw />读取当前状态</Button>{status?.phase === 'READY' && <Button type="button" disabled={busy || closed} onClick={() => { void action('review') }}>读取本安装的清除范围</Button>}{status?.canCancel && <Button type="button" variant="outline" disabled={busy || status.cancellationRequested || closed} onClick={() => { if (window.confirm('取消本次修复准备并等待临时资料清理？')) void action('cancel') }}>安全取消修复</Button>}<Button type="button" variant="outline" disabled={!ready || busy || closed || !canExit} onClick={() => { void action('exit') }}>结束修复入口</Button></div></Section>{status?.phase === 'REVIEW_READY' && status.scope && <Section title="确认重新初始化的范围" description="确认后将清除以下本安装资料。此入口不会恢复已有的密码或账号。"><p>已读取 {status.scope.presentTreeCount} 类当前资料目录。</p><ul>{status.scope.scope.map(line => <li key={line}>{line}</li>)}</ul><div className="maintenance-confirmations"><Toggle label="我已核对以上清除范围" value={scopeRead} onChange={setScopeRead} /><Toggle label="我理解这些资料将被清除，恢复它们需要已有的完整备份" value={deletion} onChange={setDeletion} /><Toggle label="我理解完成后必须重新建立学校与管理员" value={identity} onChange={setIdentity} /></div><Button type="button" disabled={busy || closed || !scopeRead || !deletion || !identity} onClick={() => { void action('confirm') }}>明确确认重新初始化</Button></Section>}</main></div>
}
