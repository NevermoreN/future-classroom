import { useEffect, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Field, Section, Toggle } from './AdminForms'
import { Download, FileUp, RefreshCw, ShieldCheck, Trash2 } from './components/icons'
import { AdminHttpApi } from './api/admin-client'
import { ApiError, isAborted, trustedApiBase } from './api/client'
import { MaintenanceHttpApi, MAX_BACKUP_BYTES, forgetMaintenance, loadMaintenance, maintenanceTerminal, rememberMaintenance, type ActiveMaintenanceJob, type MaintenanceCredential, type MaintenanceKind, type MaintenanceMapping, type MaintenancePhase, type MaintenanceSnapshot, type MappingReview } from './api/maintenance-client'
import { ProtocolFault, type Session } from './api/protocol'
import { downloadMaintenance } from './maintenance-download'
const phaseLabels: Record<MaintenancePhase, string> = { WAITING: '等待维护处理', READY_FOR_UPLOAD: '等待上传备份文件', UPLOADING: '正在传输备份', UPLOADED: '备份已上传，等待预检', WORKING: '正在检查与准备', MAPPING_REQUIRED: '等待明确跨安装映射', REVIEW_READY: '预检完成，等待核对与确认', CONFIRMING: '正在确认恢复边界', DRAINING: '正在停止普通请求与播放', PREPARING_DATABASE: '正在准备数据切换', SEALING: '正在封存切换资料', COMMITTING: '正在提交切换，请勿中断', RETAINED: '已保留现场，需要重新启动核对', FINISHED: '任务已完成', CANCELLED: '任务已取消', FAILED: '任务未完成' }
const kindLabels: Record<MaintenanceKind, string> = { EXPORT: '导出完整备份', IMPORT: '恢复完整备份', RESET: '重新初始化' }
const noDirty = (_dirty: boolean) => undefined
function bytesLabel(value: string | number): string { const count = Number(value); return count >= 1024 ** 3 ? `${(count / 1024 ** 3).toFixed(2)} GiB` : count >= 1024 ** 2 ? `${(count / 1024 ** 2).toFixed(2)} MiB` : `${(count / 1024).toFixed(1)} KiB` }
function MappingEditor({ value, busy, submit, dirty }: { value: MappingReview; busy: boolean; submit: (mapping: MaintenanceMapping) => void; dirty: () => void }) {
  const [group, setGroup] = useState<'classes' | 'subjects' | 'principals'>('classes'), [page, setPage] = useState(0)
  const [selections, setSelections] = useState<Record<'classes' | 'subjects' | 'principals', Record<string, string>>>({ classes: {}, subjects: {}, principals: {} })
  const groups = { classes: '班级', subjects: '科目', principals: '账号' } as const
  const rows = value.source[group], selected = selections[group], total = Object.values(groups).reduce((sum, _, index) => sum + value.source[(Object.keys(groups) as (keyof typeof groups)[])[index]!].length, 0), complete = (Object.keys(groups) as (keyof typeof groups)[]).every(key => value.source[key].every(row => !!selections[key][row.id])), done = Object.values(selections).reduce((sum, map) => sum + Object.keys(map).filter(id => !!map[id]).length, 0)
  return <Section title="明确映射到当前安装" description="逐项选择目标，不按名称自动猜测。映射不会复制密码或授予新权限；目标账号须已有所需任教范围。"><p>来源：{value.source.schoolName} → 目标：{value.target.schoolName}</p><div className="admin-action-row">{Object.entries(groups).map(([key, name]) => <Button type="button" key={key} variant={group === key ? 'default' : 'outline'} onClick={() => { setGroup(key as keyof typeof groups); setPage(0) }}>{name}</Button>)}<span>已选择 {done} / {total} 项</span></div><form onSubmit={event => { event.preventDefault(); const pairs = (key: keyof typeof groups) => value.source[key].map(row => ({ source: row.id, target: selections[key][row.id]! })); submit({ expectedRevision: value.currentRevision, sourceSchoolId: value.source.schoolId, targetSchoolId: value.target.schoolId, classes: pairs('classes'), subjects: pairs('subjects'), principals: pairs('principals') }) }}><fieldset className="admin-fieldset" disabled={busy}><table className="admin-table"><thead><tr><th>来源{groups[group]}</th><th>当前安装中的目标{groups[group]}</th></tr></thead><tbody>{rows.slice(page * 20, page * 20 + 20).map(row => <tr key={row.id}><th>{row.name}</th><td><select aria-label={`为${row.name}选择目标${groups[group]}`} value={selected[row.id] ?? ''} onChange={e => { setSelections(all => ({ ...all, [group]: { ...all[group], [row.id]: e.target.value } })); dirty() }}><option value="">明确选择目标</option>{value.target[group].map(target => <option key={target.id} value={target.id} disabled={Object.entries(selected).some(([source, id]) => source !== row.id && id === target.id)}>{target.name}</option>)}</select></td></tr>)}</tbody></table><div className="admin-action-row"><Button type="button" variant="outline" disabled={page === 0} onClick={() => setPage(old => old - 1)}>上一页</Button><span>{rows.length ? page * 20 + 1 : 0}–{Math.min(rows.length, page * 20 + 20)} / {rows.length}</span><Button type="button" variant="outline" disabled={(page + 1) * 20 >= rows.length} onClick={() => setPage(old => old + 1)}>下一页</Button><Button type="submit" disabled={!complete}>按这些映射重新预检</Button></div></fieldset></form></Section>
}
export default function MaintenancePanel({ session, onDirty = noDirty, onClose }: { session: Session | null; onDirty?: (dirty: boolean) => void; onClose?: () => void }) {
  const [api] = useState(() => new MaintenanceHttpApi(trustedApiBase(import.meta.env.BASE_URL, window.location.href))), [admin] = useState(() => new AdminHttpApi(trustedApiBase(import.meta.env.BASE_URL, window.location.href)))
  const credential = useRef<MaintenanceCredential | undefined>(loadMaintenance()), [job, setJob] = useState<MaintenanceSnapshot | null>(null), jobRef = useRef<MaintenanceSnapshot | null>(null), [taskId, setTaskId] = useState(credential.current?.id ?? ''), [file, setFile] = useState<File | null>(null), [mode, setMode] = useState<'ORDINARY' | 'MAPPED'>('ORDINARY'), [busy, setBusy] = useState(false), [notice, setNotice] = useState(''), [reviewed, setReviewed] = useState(false), [replacement, setReplacement] = useState(false), [mappingDirty, setMappingDirty] = useState(false), [downloaded, setDownloaded] = useState(0), [downloading, setDownloading] = useState(false)
  const operation = useRef<AbortController | null>(null), poll = useRef<AbortController | null>(null), locked = useRef(false), live = useRef(true), failures = useRef(0), csrf = useRef(session?.csrf); csrf.current = session?.csrf
  const [otherJob, setOtherJob] = useState<ActiveMaintenanceJob | null>(null)
  const hasSession = !!session, otherTaskActive = otherJob !== null
  useEffect(() => { onDirty(busy || mappingDirty || file !== null) }, [busy, mappingDirty, file, onDirty])
  function apply(next: MaintenanceSnapshot) { const previous = jobRef.current; if (previous?.phase !== next.phase || previous?.review?.currentRevision !== next.review?.currentRevision) { setReviewed(false); setReplacement(false) } jobRef.current = next; setJob(next); failures.current = 0 }
  function failed(error: unknown, mutation = false) {
    if (isAborted(error)) return
    failures.current++
    if (error instanceof ApiError && error.status === 401) { setNotice('普通账号会话暂不可用；本页维护任务凭据仍保留，将继续核对独立维护进度。'); return }
    if (error instanceof ApiError && error.status === 403) { setNotice('此维护操作需要本机入口和有效的当前任务授权。原任务凭据已保留，请核对访问地址。'); return }
    if (error instanceof ApiError && error.status === 409) { setNotice('任务状态或当前资料版本已有变化，请读取最新进度再核对操作。'); return }
    setNotice(error instanceof ProtocolFault ? error.message : mutation ? '操作结果尚未确认，任务凭据已保留。请读取实际进度，不会自动重复提交。' : error instanceof Error && !(error instanceof ApiError) ? error.message : '维护进度暂时无法读取，请检查连接后重试。')
  }
  async function refresh(explicit = true) {
    const current = credential.current; if (!current) return
    const controller = new AbortController(); poll.current?.abort(); poll.current = controller
    try { const result = await api.readStatus(current, controller.signal); if (live.current && poll.current === controller && credential.current?.id === current.id) { apply(result.data.job); if (explicit) setNotice('已读取当前维护状态。') } }
    catch (error) { if (live.current && poll.current === controller) failed(error) }
  }
  async function refreshActive(explicit = false) {
    if (!csrf.current || credential.current) return
    const controller = new AbortController(); poll.current?.abort(); poll.current = controller
    try {
      const current = await api.readActive(controller.signal)
      if (live.current && !credential.current && poll.current === controller) {
        setOtherJob(current)
        if (explicit || !current && otherTaskActive) setNotice(current ? '已读取当前维护状态。' : '维护位置已释放，可以开始新任务。')
      }
    } catch (error) { if (explicit && live.current && poll.current === controller) failed(error) }
  }
  async function abandon() {
    const token = csrf.current
    if (!token || !otherJob?.canAbandon || locked.current) return
    if (!window.confirm('取消等待中的维护任务？已上传的暂存文件将清理，正式资料不会被修改。')) return
    const controller = new AbortController(); operation.current = controller; locked.current = true; setBusy(true)
    poll.current?.abort()
    try {
      const current = await api.abandon(otherJob.id, token, controller.signal)
      if (live.current && operation.current === controller) {
        setOtherJob(current)
        setNotice(current ? '已请求取消，正在等待资源清理。' : '维护位置已释放，可以开始新任务。')
      }
    } catch (error) { if (live.current && operation.current === controller) { failed(error, true); await refreshActive() } }
    finally { if (operation.current === controller) { locked.current = false; if (live.current) setBusy(false) } }
  }
  useEffect(() => {
    live.current = true; if (credential.current) void refresh(false)
    return () => { live.current = false; operation.current?.abort(); poll.current?.abort() }
  }, [])
  useEffect(() => {
    if (taskId || !hasSession) return
    let stopped = false, timer: ReturnType<typeof setTimeout> | undefined
    const tick = async () => {
      if (!locked.current && document.visibilityState === 'visible') await refreshActive()
      if (!stopped && otherTaskActive) timer = setTimeout(tick, 2000)
    }
    void tick()
    return () => { stopped = true; if (timer) clearTimeout(timer) }
  }, [taskId, hasSession, otherTaskActive])
  useEffect(() => {
    if (!taskId) return
    let stopped = false, timer: ReturnType<typeof setTimeout> | undefined
    const tick = async () => { if (stopped || !credential.current || jobRef.current && maintenanceTerminal(jobRef.current.phase)) return; if (document.visibilityState === 'visible' && !locked.current) await refresh(false); if (!stopped) timer = setTimeout(tick, failures.current ? Math.min(15000, 2000 * 2 ** Math.min(failures.current, 3)) : 2000) }
    timer = setTimeout(tick, 1500); const visible = () => { if (document.visibilityState === 'visible' && !locked.current) void refresh(false) }; document.addEventListener('visibilitychange', visible)
    return () => { stopped = true; if (timer) clearTimeout(timer); document.removeEventListener('visibilitychange', visible) }
  }, [taskId])
  async function create(kind: MaintenanceKind) {
    if (!session || locked.current || job && !maintenanceTerminal(job.phase)) return
    if (kind === 'IMPORT' && (!file || !file.size || file.size > MAX_BACKUP_BYTES)) { setNotice('请选择容量范围内的完整备份文件。'); return }
    const controller = new AbortController(); operation.current = controller; locked.current = true; setBusy(true); setNotice('正在建立维护任务…')
    try {
      const status = await admin.read('status', controller.signal), input = kind === 'IMPORT' ? { kind, expectedRevision: status.revision, mode, fileName: file!.name, bytes: String(file!.size) } as const : { kind, expectedRevision: status.revision }
      const result = await api.createJob(input, session.csrf, controller.signal), capability = { id: result.data.job.id, proof: result.data.proof }
      if (operation.current !== controller || controller.signal.aborted) return
      credential.current = capability; rememberMaintenance(capability)
      if (!live.current) return
      setTaskId(capability.id); apply(result.data.job); setMappingDirty(false); setNotice(kind === 'IMPORT' ? '任务已建立，正在上传所选备份…' : '维护任务已建立，正在准备…')
      if (kind === 'IMPORT') { const uploaded = await api.upload(capability, file!, session.csrf, controller.signal); if (live.current && operation.current === controller) { apply(uploaded.data.job); setFile(null); setNotice('备份上传已完成；请先执行只读预检，再核对恢复范围。') } }
    } catch (error) { if (live.current && operation.current === controller) { failed(error, true); if (!credential.current) await refreshActive() } }
    finally { if (operation.current === controller) { locked.current = false; if (live.current) setBusy(false) } }
  }
  async function action(name: 'preflight' | 'mapping' | 'confirm' | 'cancel', input?: MaintenanceMapping | { expectedRevision: string; reviewedData: true; understoodReplacement: true }) {
    const current = credential.current; if (!current || locked.current && name !== 'cancel') return
    if (name === 'cancel') { if (!jobRef.current?.canCancel || jobRef.current.cancellationRequested) return; operation.current?.abort() }
    const controller = new AbortController(); operation.current = controller; locked.current = true; setBusy(true); setNotice(name === 'cancel' ? '正在请求安全取消，等待服务端清理确认…' : '正在提交本次维护操作…')
    try { const result = await api.action(current, name, input, csrf.current, controller.signal); if (live.current && operation.current === controller) { apply(result.data.job); setMappingDirty(false); setNotice('已接收维护状态，以当前任务进度为准。') } }
    catch (error) { if (live.current && operation.current === controller) failed(error, true) }
    finally { if (operation.current === controller) { locked.current = false; if (live.current) setBusy(false) } }
  }
  async function download() {
    const current = credential.current; if (!current || !job || job.kind !== 'EXPORT' || job.phase !== 'FINISHED' || !job.fileName || !job.bytes || locked.current) return
    const controller = new AbortController(); operation.current = controller; locked.current = true; setBusy(true); setDownloading(true); setDownloaded(0); setNotice('请选择备份保存位置。')
    try { await downloadMaintenance(api.fileRequest(current), job.fileName, Number(job.bytes), controller.signal, bytes => { if (live.current && operation.current === controller) setDownloaded(bytes) }); if (live.current && operation.current === controller) setNotice('完整备份数据已交付保存，请在浏览器下载记录或所选位置查看文件。') }
    catch (error) { if (live.current && operation.current === controller) { if (isAborted(error)) setNotice('本次下载已停止，服务器中的完整备份仍可重新下载。'); else failed(error) } }
    finally { if (operation.current === controller) { locked.current = false; if (live.current) { setBusy(false); setDownloading(false) } } }
  }
  function closeTask() { if ((!job || !maintenanceTerminal(job.phase)) && !window.confirm('当前维护操作可能仍在继续。关闭此任务入口不会撤销已提交的恢复，确认继续？')) return; operation.current?.abort(); poll.current?.abort(); forgetMaintenance(); credential.current = undefined; jobRef.current = null; setJob(null); setTaskId(''); setNotice(''); setFile(null); setMappingDirty(false); onDirty(false); onClose?.() }
  const active = !!job && !maintenanceTerminal(job.phase), canStart = !!session && !busy && !active && !taskId, review = job?.review
  if (!taskId && session && otherJob) return <section className="maintenance-workspace">
    <p role="status" className="admin-resource-status">{notice || '本机已有维护任务。完成或取消后即可开始新任务。'}</p>
    <Section title={`${kindLabels[otherJob.kind]} · 任务 ${otherJob.id}`}>
      <div className="maintenance-phase"><ShieldCheck size={24} /><strong>{phaseLabels[otherJob.phase]}</strong></div>
      {otherJob.cancellationRequested && <p>正在等待资源清理。</p>}
      <div className="admin-action-row">
        <Button type="button" variant="outline" disabled={busy} onClick={() => { void refreshActive(true) }}><RefreshCw />读取当前进度</Button>
        {otherJob.canAbandon && <Button type="button" variant="outline" disabled={busy} onClick={() => { void abandon() }}>取消等待中的任务</Button>}
      </div>
    </Section>
  </section>
  return <section className="maintenance-workspace"><p role="status" className="admin-resource-status">{notice || (taskId && !job ? '正在读取当前页面的维护任务…' : '管理完整备份与资料恢复。')}</p>{!taskId && session && <><div className="admin-two-columns"><Section title="导出完整备份" description="包含课表、设置布局、教学内容与资料原件；不包含账号口令或恢复码，恢复保留当前安装账号与权限。请妥善保管备份文件。"><Button type="button" disabled={!canStart} onClick={() => { void create('EXPORT') }}><Download />创建完整备份</Button></Section><Section title="上传完整备份并预检" description="上传和预检不等于确认恢复；核对范围并明确确认后才会切换资料。"><Field label="完整备份文件"><Input type="file" disabled={busy} onChange={e => { setFile(e.target.files?.[0] ?? null); e.target.value = '' }} /></Field>{file && <p>{file.name} · {bytesLabel(file.size)}</p>}<Field label="恢复方式"><select disabled={busy} value={mode} onChange={e => setMode(e.target.value as 'ORDINARY' | 'MAPPED')}><option value="ORDINARY">恢复本安装的完整备份</option><option value="MAPPED">跨安装恢复：明确映射后预检</option></select></Field><Button type="button" disabled={!canStart || !file} onClick={() => { void create('IMPORT') }}><FileUp />建立任务并上传</Button></Section></div><Section title="重新初始化" description="清除本安装中的教学资料并重新创建学校与管理员。先准备范围清单，不会在这一步清除资料。"><p>建议先导出完整备份；最终确认后，恢复当前资料需要已有的完整备份。</p><Button type="button" variant="outline" disabled={!canStart} onClick={() => { if (window.confirm('开始读取重新初始化的实际影响范围？这一步不会执行清除。')) void create('RESET') }}><Trash2 />核对重新初始化范围</Button></Section></>}{taskId && <Section title={job ? `${kindLabels[job.kind]} · 任务 ${job.id}` : `维护任务 ${taskId}`}><div className="maintenance-phase"><ShieldCheck size={24} /><strong>{job ? phaseLabels[job.phase] : '等待实际任务状态'}</strong></div>{job && <><p>{job.fileName ?? ''}{job.bytes ? ` · ${bytesLabel(job.bytes)}` : ''}</p>{job.cancellationRequested && !maintenanceTerminal(job.phase) && <p>取消请求已送达，正在等待资源清理。</p>}{job.error && <p role="alert" className="notice">{job.error}</p>}{job.phase === 'COMMITTING' && <p className="notice">正在执行不可取消的资料切换，请不要关闭程序或断电。</p>}{job.phase === 'RETAINED' && <p className="notice">资料切换未完成，系统已保留现场。请保留现有文件并重新启动核对。</p>}{job.restartRequired && <p>此任务需要重新启动未来教室。请从桌面或开始菜单再次启动，并使用当前安装的账号重新登录；重新初始化完成后需重新建立学校与管理员。</p>}</>}<div className="admin-action-row"><Button type="button" variant="outline" onClick={() => { void refresh() }}><RefreshCw />读取当前进度</Button>{job?.canCancel && <Button type="button" variant="outline" disabled={job.cancellationRequested} onClick={() => { if (window.confirm('请求安全取消当前维护任务？已越过资料切换边界的操作无法撤销。')) void action('cancel') }}>请求安全取消</Button>}{downloading && <Button type="button" variant="outline" onClick={() => operation.current?.abort()}>停止本次下载</Button>}{job?.phase === 'UPLOADED' && <Button type="button" disabled={busy || !session} onClick={() => { void action('preflight') }}>只读预检此备份</Button>}{(!job || maintenanceTerminal(job.phase)) && <Button type="button" variant="outline" disabled={busy} onClick={closeTask}>{job ? '结束本页任务' : '关闭此任务入口'}</Button>}</div>{job?.kind === 'EXPORT' && job.phase === 'FINISHED' && <><p>SHA-256：<code className="maintenance-digest">{job.sha256 ?? '服务未返回摘要'}</code></p><Button type="button" disabled={busy || !session} onClick={() => { void download() }}><Download />保存完整备份文件</Button>{downloading && job.bytes && <div className="maintenance-download-progress"><progress value={downloaded} max={Number(job.bytes)} /><span>{bytesLabel(downloaded)} / {bytesLabel(job.bytes)}</span></div>}</>}</Section>}{job?.phase === 'MAPPING_REQUIRED' && job.mapping && <MappingEditor key={`${job.id}/${job.mapping.currentRevision}`} value={job.mapping} busy={busy || !session} dirty={() => setMappingDirty(true)} submit={mapping => { void action('mapping', mapping) }} />}{job?.phase === 'REVIEW_READY' && (review || job.resetReview) && <Section title={job.kind === 'RESET' ? '重新初始化影响范围' : '实际备份预检结果'} description="请完整核对，再勾选两项确认。页面刷新、连接中断不会自动再次提交恢复。">{review && <dl className="admin-status-grid">{[['备份所属学校', review.schoolId], ['备份修订', review.sourceRevision], ['当前资料修订', review.currentRevision], ['文档记录', review.documentCount], ['课堂资料原件', String(review.materialCount)], ['独立图片原件', String(review.profileMediaCount)], ['数据库', bytesLabel(review.databaseBytes)], ['资料原件大小', bytesLabel(review.materialBytes)], ['独立图片大小', bytesLabel(review.profileMediaBytes)], ['完整数据大小', bytesLabel(review.payloadBytes)]].map(([label, value]) => <div key={label}><dt>{label}</dt><dd>{value}</dd></div>)}</dl>}{job.resetReview && <><p>已核对本安装的 {job.resetReview.presentTreeCount} 类实际资料目录，影响范围：</p><ul>{job.resetReview.scope.map(scope => <li key={scope}>{scope}</li>)}</ul></>}<div className="maintenance-confirmations"><Toggle label="我已核对以上资料、来源和影响范围" value={reviewed} onChange={setReviewed} /><Toggle label={job.kind === 'RESET' ? '我理解确认后将清除本安装资料并重新初始化' : '我理解确认后将替换当前安装资料，原有连接会停止'} value={replacement} onChange={setReplacement} /></div><Button type="button" disabled={busy || !session || !reviewed || !replacement} onClick={() => { void action('confirm', { expectedRevision: review?.currentRevision ?? job.expectedRevision, reviewedData: true, understoodReplacement: true }) }}>{job.kind === 'RESET' ? '明确确认重新初始化' : '明确确认恢复此备份'}</Button></Section>}{!session && <p className="notice">当前仅保留这个任务的有限维护进度能力，不能借此进入管理后台或创建其他任务。</p>}</section>
}
