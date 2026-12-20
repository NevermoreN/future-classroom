import type { SubjectVisualApi } from "./api/subject-visual-protocol"
import { lazy, Suspense, useEffect, useRef, useState } from 'react'
import { ArrowLeft, ArrowRight, BookOpen, Check, ChevronRight, CircleAlert, ClipboardList, FolderOpen, GraduationCap, History, LoaderCircle, LockKeyhole, LogOut, Radio, RefreshCw, Save, Settings, ShieldCheck, Trash2 } from './components/icons'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { trustedApiBase } from './api/client'
import { ContentController, draftValid, type ContentState, type EditorState } from './api/content-controller'
import type { ContentKind, ContentViewState, ScopeItem } from './api/content-protocol'
import { VoiceHttpApi } from './api/voice-client'
import { VoiceController, emptyVoice, type VoiceState } from './api/voice-controller'
import { RecorderController, type RecorderState } from './voice/recorder'
import { MaterialController, emptyMaterials, type MaterialState } from './api/material-controller'
import type { Role, Session } from './api/protocol'
const AdminWorkspace = lazy(() => import('./AdminWorkspace'))
const MaterialsPane = lazy(() => import('./MaterialsPane'))
const VoicePane = lazy(() => import('./VoicePane'))
const SubjectVisualPreview = lazy(() => import('./SubjectVisualPreview'))
const roles: Record<Role, string> = { GLOBAL_ADMIN: '全局主管理员', TEACHER_ADMIN: '教师管理员', USER: '普通用户' }
const empty: ContentState = { kind: 'HOMEWORK', page: null, editor: null, busy: false, pageBlocked: false, notice: '', previousOffset: null }
const presentationLabels: Record<ContentViewState, string> = {
  VISIBLE: '最近一次成功桌面观察中，这次提交的修订已显示。',
  HIDDEN_BY_APP: '桌面被其他应用遮挡，或工作台已打开，当前未显示这次提交。',
  HIDDEN_BY_SESSION: 'Windows 会话当前不可显示桌面内容。',
  RENDER_FAILED: '最近一次桌面呈现失败，不能确认这次提交已显示。',
  PENDING_RENDER: '尚未观察到这次提交显示；可能尚未完成呈现，或该条目不在当前显示的分页。',
  REPLACED: '当前槽位已经变化，这次原提交已被替换；当前显示的其他修订不代表原提交正在显示。',
  INACTIVE_SUBJECT: '这次提交所属的班级或科目当前未处于有效桌面范围。',
  HIDDEN_BY_COMPONENT: '对应组件当前不显示这条内容。',
  EXPIRED: '这次提交所属日期已过期，不再作为当天桌面内容显示。',
}
function Editor({ editor: e, busy, controller, api, onRevoked }: { editor: EditorState; busy: boolean; controller: ContentController | undefined; api: SubjectVisualApi; onRevoked: () => void }) {
  const bytes = new TextEncoder().encode(e.draft).byteLength
  const editable = !busy && !e.expired && ['ready', 'conflict', 'merge'].includes(e.phase)
  const canSave = !busy && !e.expired && e.phase === 'ready' && draftValid(e.draft)
  return <Card className="content-editor"><CardHeader><div className="editor-heading"><div><p className="eyebrow">{e.loaded.key.kind === 'HOMEWORK' ? '老师本人当天作业' : '班级共同当天提醒'}</p><CardTitle role="heading" aria-level={2}>{e.scope.className}{e.scope.kind === 'HOMEWORK' ? ` · ${e.scope.subjectName}` : ' · 今日提醒'}</CardTitle>{e.scope.kind === 'HOMEWORK' && <CardDescription>内容所属老师：{e.scope.ownerDisplayName}</CardDescription>}</div><span className={`editor-badge ${e.expired ? 'expired' : ''}`}>{e.expired ? '旧草稿已过期' : `修订 ${e.loaded.revision}`}</span></div><p className="server-date">白板日期 {e.loaded.today}<span>有效至 {e.loaded.expiresAt.replace('T', ' ')}</span></p></CardHeader><CardContent>
    <div aria-live="polite" aria-atomic="true">{e.notice && <p className={`content-notice ${['unknown', 'conflict', 'expired', 'scope-changed'].includes(e.phase) || e.expired ? 'attention' : ''}`}><CircleAlert size={17} />{e.notice}</p>}</div>
    {e.loaded.key.kind === 'HOMEWORK' && <Suspense fallback={<p className="loading-content" role="status">正在加载桌面显示状态…</p>}><SubjectVisualPreview api={api} target={e.loaded.key} source={e.latest ?? e.loaded} expired={e.expired} onRevoked={onRevoked} /></Suspense>}
    <label className="editor-label" htmlFor="content-text">{e.phase === 'merge' ? '你的草稿（保留，尚未提交）' : '正文（纯文本）'}<span>{bytes.toLocaleString()} / 16,384 字节</span></label>
    <textarea id="content-text" className={`content-textarea ${bytes > 16384 ? 'invalid' : ''}`} rows={10} maxLength={16384} value={e.draft} onChange={event => controller?.edit(event.target.value)} readOnly={!editable} aria-describedby="content-text-help" aria-invalid={!draftValid(e.draft)} placeholder={e.scope.kind === 'HOMEWORK' ? '填写这位老师今天布置的作业…' : '填写这个班级今天的共同提醒…'} />
    <p id="content-text-help" className="editor-help">以白板日期为准；仅支持纯文本和正常换行。保存表示持久化成功，不代表内容此刻正在白板上显示。</p>
    {e.pending && <section className="command-receipt" aria-label="原提交命令"><strong>原命令 {e.pending.command.commandId}</strong><p>原日期 {e.pending.key.date} · 原修订 {e.pending.command.expectedRevision}</p><p>原正文只保留在本页内存，离页可能丢失查询入口；未确认的命令不会重新发送。</p><Button variant="outline" disabled={busy || !['unknown', 'result'].includes(e.phase)} onClick={() => { void controller?.query() }}><History />手动查询原命令</Button></section>}
    {e.history && <section className="historical-result"><h3><Check size={17} />原命令已保存的结果（不代表当前最新）</h3><p>修订 {e.history.revision} · {e.history.updatedAt?.replace('T', ' ')}</p><pre>{e.history.text || '（原结果为空内容）'}</pre><Button variant="outline" disabled={busy || e.expired} onClick={() => { void controller?.loadLatest() }}><RefreshCw />读取当前内容核对</Button></section>}
    {e.saved && <section className="command-receipt" aria-label="桌面显示状态"><h3>已保存命令 {e.saved.command.commandId} · 桌面显示状态</h3><p>这次提交修订 {e.saved.revision}{e.saved.cleared ? ' · 这次提交已清空正文，成功保存不意味着有文字可显示。' : ''}</p><Button variant="outline" disabled={busy || e.saved.retired || !!e.pending && e.phase !== 'result'} onClick={() => { void controller?.queryPresentation() }}><RefreshCw />查询桌面显示状态</Button><p role="status">{e.presentationNotice}</p>{e.presentation && <><p>{presentationLabels[e.presentation.viewState]}</p><p>原命令已保存修订：{e.presentation.committedRevision}；当前槽位修订：{e.presentation.currentRevision === '0' ? '无当前槽位' : e.presentation.currentRevision}；最近桌面实际显示修订：{e.presentation.displayedRevision ?? '未观察到'}。</p><p>桌面观察时间：{e.presentation.observedAt?.replace('T', ' ') ?? '暂无有效观察'}；此次查询的白板时间：{e.presentation.now.replace('T', ' ')}。</p><p>原命令修订用于确认此次保存，当前槽位修订用于核对是否被替换，显示修订仅描述标注时间的桌面观察；这些结果不会覆盖上方草稿。</p></>}</section>}
    {e.latest && <section className="merge-panel"><h3>当前服务器内容 · 修订 {e.latest.revision}</h3><pre>{e.latest.text || '（当前为空内容）'}</pre><p>请对照上方草稿，明确选择。这里只更新编辑基线，不会提交。</p><div><Button variant="outline" disabled={busy || e.expired} onClick={() => controller?.acknowledgeMerge(true)}>采用服务器内容，放弃草稿</Button><Button disabled={busy || e.expired} onClick={() => controller?.acknowledgeMerge(false)}>已核对合并，保留我的草稿</Button></div></section>}
    <div className="editor-actions"><Button disabled={!canSave} onClick={() => { void controller?.save() }}>{busy && e.phase === 'saving' ? <LoaderCircle className="spinner" /> : <Save />}保存当天内容</Button><Button variant="outline" disabled={busy || e.expired || e.phase !== 'ready'} onClick={() => { if (window.confirm('将以当前修订提交空内容，并替换本页草稿。确认清空今天的这个槽位？')) void controller?.save(true) }}><Trash2 />清空当天内容</Button>{['ready', 'conflict'].includes(e.phase) && <Button variant="ghost" disabled={busy || e.expired} onClick={() => { void controller?.loadLatest() }}><RefreshCw />{e.phase === 'conflict' ? '载入最新修订（保留草稿）' : '读取当前内容'}</Button>}</div>
  </CardContent></Card>
}
export default function TeacherWorkspace({ session, onLogout, onRefresh, onRevoked, onPasswordChange }: { session: Session; onLogout: (allDevices?: boolean) => void; onRefresh: () => void; onRevoked: () => void; onPasswordChange: () => void }) {
  const [page, setPage] = useState<'HOME' | 'ADMIN' | 'MATERIALS' | 'VOICE' | ContentKind>(session.principal.role === 'GLOBAL_ADMIN' && window.location.hash.includes('/admin') ? 'ADMIN' : 'HOME'), [state, setState] = useState<ContentState>(empty)
  const [materials, setMaterials] = useState<MaterialState>(emptyMaterials), materialOwner = useRef<MaterialController | undefined>(undefined)
  const [api] = useState(() => new VoiceHttpApi(trustedApiBase(import.meta.env.BASE_URL, window.location.href)))
  const [voice, setVoice] = useState<VoiceState>(emptyVoice), voiceOwner = useRef<VoiceController | undefined>(undefined)
  const [recording, setRecording] = useState<RecorderState>({ phase: 'idle', recordingId: null, elapsedMillis: 0, cancelGesture: false }), recorder = useRef<RecorderController | undefined>(undefined)
  const voiceVisibility = useRef<(() => void) | undefined>(undefined)
  const owner = useRef<ContentController | undefined>(undefined), revoke = useRef(onRevoked)
  revoke.current = onRevoked
  useEffect(() => {
    const controller = new ContentController(api, session.csrf, setState, () => revoke.current()); owner.current = controller
    const beforeUnload = (event: BeforeUnloadEvent) => { if (controller.hasRiskyDraft() || materialOwner.current?.hasRiskyDraft() || voiceOwner.current?.hasRiskyDraft()) { event.preventDefault(); event.returnValue = '' } }
    window.addEventListener('beforeunload', beforeUnload)
    return () => {
      window.removeEventListener('beforeunload', beforeUnload)
      voiceVisibility.current?.()
      voiceVisibility.current = undefined
      recorder.current?.dispose()
      voiceOwner.current?.dispose()
      materialOwner.current?.dispose()
      controller.dispose()
      owner.current = undefined
      materialOwner.current = undefined
      voiceOwner.current = undefined
      recorder.current = undefined
    }
  }, [api, session.csrf])
  function ensureMaterials() {
    if (!materialOwner.current) materialOwner.current = new MaterialController(api, session.csrf, setMaterials, () => revoke.current())
    return materialOwner.current
  }
  function ensureVoice() {
    if (voiceOwner.current && recorder.current) return voiceOwner.current
    const voiceController = new VoiceController(api, session.csrf, setVoice, () => revoke.current(), () => recorder.current?.cancel())
    const recorderController = new RecorderController({
      onState: next => {
        setRecording(next)
        if (next.phase === 'idle') queueMicrotask(() => {
          if (voiceController.snapshot().phase === 'recording') voiceController.cancelUnsent('本次未发送录音已取消并释放麦克风。')
        })
      },
      onWav: result => { void voiceController.recorded(result) },
      onError: error => voiceController.cancelUnsent(error.message),
    })
    voiceOwner.current = voiceController
    recorder.current = recorderController
    const visibility = () => voiceController.setVisible(document.visibilityState === 'visible')
    document.addEventListener('visibilitychange', visibility)
    voiceVisibility.current = () => document.removeEventListener('visibilitychange', visibility)
    visibility()
    return voiceController
  }
  const [adminDirty, setAdminDirty] = useState(false)
  const canManage = session.principal.role !== 'USER'
  function consent() { return !(adminDirty || owner.current?.hasRiskyDraft() || materialOwner.current?.hasRiskyDraft() || voiceOwner.current?.hasRiskyDraft()) || window.confirm('本页有未保存草稿或结果尚未确认的命令。离开会丢弃本页内存信息，不会撤销已经提交的命令，也不会自动保存。确认离开？') }
  function logout(allDevices: boolean) {
    if (!consent() || (allDevices && !window.confirm('退出所有设备后，这个账号在其他页面也需要重新登录。继续退出？'))) return
    owner.current?.leave(true)
    materialOwner.current?.leave(true)
    voiceOwner.current?.leave(true)
    onLogout(allDevices)
  }
  function refreshPage() {
    if (!consent()) return
    owner.current?.leave(true); materialOwner.current?.leave(true); voiceOwner.current?.leave(true)
    window.location.reload()
  }
  function open(kind: ContentKind) { if (!canManage || !consent()) return; materialOwner.current?.leave(true); voiceOwner.current?.leave(true); setAdminDirty(false); setPage(kind); void owner.current?.loadScopes(kind, 0, true) }
  function home() { if (consent()) { owner.current?.leave(true); materialOwner.current?.leave(true); voiceOwner.current?.leave(true); setAdminDirty(false); window.history.replaceState(null, '', window.location.pathname + window.location.search); setPage('HOME') } }
  function openMaterials() { if (!canManage || !consent()) return; const controller = ensureMaterials(); owner.current?.leave(true); voiceOwner.current?.leave(true); setAdminDirty(false); setPage('MATERIALS'); void controller.loadScopes(0, true) }
  function openVoice() { if (!canManage || !consent()) return; const controller = ensureVoice(); owner.current?.leave(true); materialOwner.current?.leave(true); setAdminDirty(false); setPage('VOICE'); void controller.open() }
  function select(item: ScopeItem) { if (consent()) void owner.current?.select(item, true) }
  function reload(offset = 0) { if (page !== 'HOME' && page !== 'MATERIALS' && page !== 'VOICE' && page !== 'ADMIN' && consent()) void owner.current?.loadScopes(page, offset, true) }
  const scopes = state.page
  return <main id="main-content" className="workspace teacher-workspace">
    <nav className="teacher-navigation" aria-label="教师内容入口">
      {session.principal.role === 'GLOBAL_ADMIN' && <button type="button" aria-current={page === 'ADMIN' ? 'page' : undefined} onClick={() => { if (page !== 'ADMIN' && consent()) { owner.current?.leave(true); materialOwner.current?.leave(true); voiceOwner.current?.leave(true); setAdminDirty(false); setPage('ADMIN') } }}><Settings size={18} />全局设置</button>}
      <button type="button" aria-current={page === 'HOME' ? 'page' : undefined} onClick={home}><GraduationCap size={18} />工作台</button>
      <button type="button" disabled={!canManage} aria-current={page === 'HOMEWORK' ? 'page' : undefined} onClick={() => open('HOMEWORK')}><ClipboardList size={18} />我的今日作业</button>
      <button type="button" disabled={!canManage} aria-current={page === 'MATERIALS' ? 'page' : undefined} onClick={openMaterials}><FolderOpen size={18} />我的课堂资料</button>
      <button type="button" disabled={!canManage} aria-current={page === 'REMINDER' ? 'page' : undefined} onClick={() => open('REMINDER')}><BookOpen size={18} />今日提醒</button>
      <button type="button" disabled={!canManage} aria-current={page === 'VOICE' ? 'page' : undefined} onClick={openVoice}><Radio size={18} />语音播报</button>
    </nav>
    <div className="workspace-heading"><div><p className="eyebrow">{page === 'HOME' ? '你的课堂，从这里连接' : '以白板实际日期与授权范围为准'}</p><h1>{page === 'HOME' ? `你好，${session.principal.displayName}` : page === 'ADMIN' ? '全局设置' : page === 'VOICE' ? '语音播报' : page === 'MATERIALS' ? '我的课堂资料' : page === 'HOMEWORK' ? '我的今日作业' : '管理今日提醒'}<span className="hello-dot">。</span></h1><p>{page === 'ADMIN' ? '管理学校、桌面、课表和连接配置，所有操作按全局管理员权限执行。' : page === 'HOME' ? '账号与内容范围由白板确认，提交结果与屏幕显示分开核验。' : page === 'VOICE' ? '核对白板当前班级，按住说话、松开发送。' : page === 'MATERIALS' ? '选择老师与科目目录，上传、校验后添加；下载到当前设备。' : page === 'HOMEWORK' ? '选择实际老师、班级和科目；每次保存检查当前修订。' : '共同提醒覆盖受管班级，不受你本人任教班级限制。'}</p></div><div className="workspace-top-actions"><Button variant="outline" onClick={() => { if (consent()) { owner.current?.leave(true); materialOwner.current?.leave(true); voiceOwner.current?.leave(true); onPasswordChange() } }}><LockKeyhole />修改密码</Button>{page !== 'HOME' && <Button variant="outline" onClick={home}><ArrowLeft />返回工作台</Button>}<Button variant="outline" onClick={() => { if (consent()) { owner.current?.leave(true); materialOwner.current?.leave(true); voiceOwner.current?.leave(true); onRefresh() } }}><RefreshCw />核对会话</Button><Button variant="outline" onClick={refreshPage}><RefreshCw />刷新页面</Button></div></div>
    {page === 'ADMIN' ? <Suspense fallback={<p className="loading-content" role="status">正在加载全局设置…</p>}><AdminWorkspace session={session} onRevoked={onRevoked} onDirtyChange={setAdminDirty} /></Suspense> : page === 'HOME' ? <>
      <section className="identity-summary" aria-label="当前授权"><div className="avatar"><GraduationCap size={28} /></div><div><strong>{session.principal.displayName}</strong><span>{roles[session.principal.role]}</span></div><div className="summary-divider" /><div><small>白板当前班级</small><strong>{session.currentClassId === null ? '尚未绑定班级' : `班级 ID ${session.currentClassId}`}</strong></div><span className="verified"><ShieldCheck size={15} />白板已确认</span></section>
      <div className="section-label"><h2>教师工作台</h2><span>保存、查询与结果核对</span></div>
      <div className="feature-grid">
        <Card className="feature-card"><CardContent><span className="feature-icon blue"><ClipboardList size={24} /></span><h3>我的今日作业</h3><p>读取和管理真实任教老师的当天作业</p><Button variant="ghost" disabled={!canManage} onClick={() => open('HOMEWORK')}>{canManage ? '管理今日作业' : '当前账号无管理权限'}<ChevronRight size={16} /></Button></CardContent></Card>
        <Card className="feature-card"><CardContent><span className="feature-icon violet"><FolderOpen size={24} /></span><h3>我的课堂资料</h3><p>上传、管理真实课堂文件，下载到当前设备</p><Button disabled={!canManage} variant="ghost" onClick={openMaterials}>管理课堂资料<ChevronRight size={16} /></Button></CardContent></Card>
        <Card className="feature-card"><CardContent><span className="feature-icon peach"><Radio size={24} /></span><h3>语音播报</h3><p>向已授权的班级发起播报</p><Button disabled={!canManage} variant="ghost" onClick={openVoice}>打开语音播报<ChevronRight size={16} /></Button></CardContent></Card>
        <Card className="feature-card"><CardContent><span className="feature-icon green"><BookOpen size={24} /></span><h3>今日提醒</h3><p>管理本安装学校共同的当天提醒</p><Button variant="ghost" disabled={!canManage} onClick={() => open('REMINDER')}>{canManage ? '查看共同提醒' : '当前账号无管理权限'}<ChevronRight size={16} /></Button></CardContent></Card>
      </div>
      <Card className="scope-card"><CardHeader><CardTitle role="heading" aria-level={2}>内容按白板授权读取</CardTitle><CardDescription>班级、科目和内容所属老师的名称由服务返回。进入作业或提醒后分页加载，不以页面输入扩展权限。</CardDescription></CardHeader><CardContent><p className="empty-scope">未保存草稿仅保留在本页内存。切换、刷新或离页前会提示；撤销会话后立即停止操作并清除编辑信息。</p></CardContent></Card>
    </> : page === 'VOICE' ? <Suspense fallback={<p className="loading-content" role="status">正在加载语音播报…</p>}><VoicePane state={voice} controller={voiceOwner.current} recorder={recorder.current} recording={recording} /></Suspense> : page === 'MATERIALS' ? <Suspense fallback={<p className="loading-content" role="status">正在加载课堂资料…</p>}><MaterialsPane state={materials} controller={materialOwner.current} consent={consent} /></Suspense> : <>
      <div className="content-toolbar"><span><BookOpen size={16} />{scopes && scopes.kind === page ? `白板日期 ${scopes.today}` : '正在核对白板日期与范围'}</span><Button variant="outline" disabled={state.busy} onClick={() => reload()}><RefreshCw />重新加载范围</Button></div>
      {state.notice && <p className="content-notice attention" role="status"><CircleAlert size={17} />{state.notice}</p>}
      {state.busy && !scopes && <p className="loading-content" role="status"><LoaderCircle className="spinner" />正在读取白板授权范围…</p>}
      {scopes && scopes.kind === page && <Card className="scope-picker"><CardHeader><div className="scope-picker-heading"><div><CardTitle role="heading" aria-level={2}>{page === 'HOMEWORK' ? '选择实际作业范围' : '选择共同提醒班级'}</CardTitle><CardDescription>{scopes.total === 0 ? '当前没有可管理的有效范围。' : `第 ${scopes.offset + 1}–${scopes.offset + scopes.items.length} 项，共 ${scopes.total} 项（每页最多 20 项）`}</CardDescription></div></div></CardHeader><CardContent><div className="scope-options">{scopes.items.map(item => <button type="button" className={`scope-option ${state.editor && state.editor.scope.classId === item.classId && (item.kind !== 'HOMEWORK' || state.editor.scope.kind === 'HOMEWORK' && state.editor.scope.subjectId === item.subjectId && state.editor.scope.ownerTeacherId === item.ownerTeacherId) ? 'selected' : ''}`} key={item.kind === 'HOMEWORK' ? `${item.classId}/${item.subjectId}/${item.ownerTeacherId}` : item.classId} disabled={state.busy || state.pageBlocked} onClick={() => select(item)}><strong>{item.className}</strong>{item.kind === 'HOMEWORK' && <><span>{item.subjectName}</span><small>{item.ownerDisplayName}</small></>}<ChevronRight size={15} /></button>)}</div><div className="scope-pagination"><Button variant="outline" disabled={state.busy || state.pageBlocked || state.previousOffset === null} onClick={() => reload(state.previousOffset!)}><ArrowLeft />上一页</Button><Button variant="outline" disabled={state.busy || state.pageBlocked || scopes.nextOffset === null} onClick={() => reload(scopes.nextOffset!)}>下一页<ArrowRight /></Button></div></CardContent></Card>}
      {state.editor && <Editor editor={state.editor} busy={state.busy} controller={owner.current} api={api} onRevoked={onRevoked} />}
      {state.busy && scopes && <p className="loading-content" role="status"><LoaderCircle className="spinner" />正在向白板核对…</p>}
    </>}
    <div className="logout-row"><Button variant="ghost" onClick={() => logout(true)}>退出所有设备</Button><Button variant="outline" onClick={() => logout(false)}><LogOut />退出本页</Button></div>
    <aside className="bottom-reminder-action" aria-label="今日提醒快捷入口"><Button disabled={!canManage} onClick={() => open('REMINDER')}><Radio size={20} />管理今日提醒<ChevronRight size={17} /></Button></aside>
  </main>
}
