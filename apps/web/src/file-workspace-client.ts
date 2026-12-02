/// <reference lib="dom" />
import { DISPLAY_DATETIME_BINDING, formatDisplayDateTime as canonicalFormatDisplayDateTime } from './tokens.ts'
import type { MessageValues } from './i18n.ts'
import './i18n.ts'
import { clientTemplate as canonicalClientTemplate, clientTemplateSlot as canonicalClientTemplateSlot, cloneClientTemplate as canonicalCloneClientTemplate } from './client-templates.ts'
import { ASCII_BYTES_BINDING, formatIsolatedBytes as canonicalFormatClientBytes } from './display-format.ts'
// Module-local alias: the binding source defines it again from ASCII_BYTES_BINDING.
const formatClientBytes = canonicalFormatClientBytes
const clientTemplate = canonicalClientTemplate
const clientTemplateSlot = canonicalClientTemplateSlot
const cloneClientTemplate = canonicalCloneClientTemplate
const formatDisplayDateTime = canonicalFormatDisplayDateTime

export const WORKSPACE_EDIT_BYTES=1024*1024
export const WORKSPACE_BINARY_BYTES=2*1024*1024
export interface WorkspaceEntry { name:string;path:string;kind:'file'|'directory'|'symlink';sizeBytes:number;mode:number;mtime:string }
export interface WorkspaceText { path:string;content:string;sizeBytes:number;mtime:string }
type WorkspaceRequest=Record<string,unknown>
type WorkspaceSend=(body:WorkspaceRequest)=>Promise<unknown>
type WorkspaceConfirm=(options:Record<string,unknown>)=>Promise<string|boolean|null>
function workspaceObject(value:unknown):value is Record<string,unknown>{return !!value&&typeof value==='object'&&!Array.isArray(value)}
export function workspacePath(value:unknown,root=false):string{
  if(typeof value!=='string'||!value.isWellFormed()||new TextEncoder().encode(value).length>4096||/[\u0000-\u001f\u007f-\u009f\u2028\u2029\\]/.test(value)||value.startsWith('/')||/^[a-z]:/i.test(value))throw new Error('invalid_account_path')
  if(value===''&&root)return value
  if(value==='.trash'||value.startsWith('.trash/'))throw new Error('invalid_account_path')
  if(value.split('/').some(part=>!part||part==='.'||part==='..'))throw new Error('invalid_account_path')
  return value
}
export function workspaceLeaf(value:unknown):string{const path=workspacePath(value);if(path.includes('/'))throw new Error('name_must_be_one_leaf');return path}
/** Parses an operator-entered octal mode and enforces the approved ceiling (0640 file / 0750 folder). */
export function workspaceMode(value:unknown,ceiling:number):number{
  if(typeof value!=='string'||!/^0?[0-7]{3}$/.test(value.trim()))throw new Error('invalid_file_mode')
  if(!Number.isSafeInteger(ceiling)||ceiling<=0||ceiling>0o7777)throw new Error('invalid_file_mode_ceiling')
  const mode=Number.parseInt(value.trim(),8)
  if(mode<=0||(mode&~ceiling)!==0)throw new Error('file_mode_exceeds_ceiling')
  return mode
}
export function workspaceTextBytes(value:unknown):number{if(typeof value!=='string'||!value.isWellFormed())throw new Error('invalid_unicode_text');const bytes=new TextEncoder().encode(value).length;if(bytes>WORKSPACE_EDIT_BYTES)throw new Error('editor_limit_exceeded');return bytes}
function workspaceTime(value:unknown):value is string{if(typeof value!=='string'||!/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d{1,3})?Z$/.test(value))return false;const date=new Date(value);if(!Number.isFinite(date.getTime()))return false;const normalized=value.includes('.')?value.replace(/\.(\d{1,3})Z$/,(_,digits:string)=>'.'+digits.padEnd(3,'0')+'Z'):value.replace(/Z$/,'.000Z');return date.toISOString()===normalized}
export function workspaceEntry(value:unknown,path?:string):WorkspaceEntry{
  if(!workspaceObject(value)||typeof value.name!=='string'||typeof value.path!=='string'||!['file','directory','symlink'].includes(String(value.kind))||typeof value.sizeBytes!=='number'||!Number.isSafeInteger(value.sizeBytes)||value.sizeBytes<0||typeof value.mode!=='number'||!Number.isSafeInteger(value.mode)||value.mode<0||value.mode>0o7777||!workspaceTime(value.mtime))throw new Error('invalid_file_entry')
  const actual=workspacePath(value.path);if((path!==undefined&&actual!==path)||value.name!==actual.split('/').at(-1))throw new Error('wrong_file_target')
  return value as unknown as WorkspaceEntry
}
export function workspaceListing(value:unknown,directory:string):WorkspaceEntry[]{
  workspacePath(directory,true)
  if(!workspaceObject(value)||!Array.isArray(value.entries)||value.entries.length>10000)throw new Error('invalid_directory_listing')
  const paths=new Set<string>();return value.entries.map(raw=>{const row=workspaceEntry(raw);if(row.path.split('/').slice(0,-1).join('/')!==directory||paths.has(row.path))throw new Error('wrong_directory_entry');paths.add(row.path);return row})
}
export function workspaceText(value:unknown,path:string):WorkspaceText{
  if(!workspaceObject(value)||value.path!==workspacePath(path)||typeof value.content!=='string'||typeof value.sizeBytes!=='number'||workspaceTextBytes(value.content)!==value.sizeBytes||!workspaceTime(value.mtime))throw new Error('invalid_file_text')
  return value as unknown as WorkspaceText
}
export function workspaceBinary(value:unknown,path:string):Uint8Array{
  if(!workspaceObject(value)||value.path!==workspacePath(path)||typeof value.contentBase64!=='string'||value.contentBase64.length>Math.ceil(WORKSPACE_BINARY_BYTES/3)*4||!Number.isSafeInteger(value.sizeBytes)||!workspaceTime(value.mtime)||!/^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/.test(value.contentBase64))throw new Error('invalid_binary_file')
  let binary:string;try{binary=atob(value.contentBase64)}catch{throw new Error('invalid_binary_file')}
  if(binary.length!==value.sizeBytes||binary.length>WORKSPACE_BINARY_BYTES||btoa(binary)!==value.contentBase64)throw new Error('invalid_binary_file')
  return Uint8Array.from(binary,character=>character.charCodeAt(0))
}
export function workspaceCharsetLimit(charset:string):number{return charset==='US-ASCII'?0x7f:0xff}
/** Text of a single-byte file; a byte outside the charset refuses, because it would show the wrong character. */
export function workspaceDecoded(value:unknown,path:string,charset:string):WorkspaceText{
  const bytes=workspaceBinary(value,path),limit=workspaceCharsetLimit(charset)
  if(bytes.some(byte=>byte>limit))throw new Error('charset_mismatch')
  const content=Array.from(bytes,byte=>String.fromCharCode(byte)).join('')
  return{path,content,sizeBytes:workspaceTextBytes(content),mtime:(value as {mtime:string}).mtime}
}
export function workspaceWriteUncertain(error:unknown):boolean{const failure=workspaceObject(error)?error:{},details=workspaceObject(failure.details)?failure.details:{};if(['unknownOutcome','verificationRequired','stateChanged','needsAttention'].some(key=>failure[key]===true||details[key]===true))return true;return !(failure.stateChanged===false||details.stateChanged===false)}

export interface WorkspaceState{directory:string;hasListed:boolean;entries:WorkspaceEntry[];opened:WorkspaceText|null;draft:string;dirty:boolean;busy:boolean;loading:boolean;uncertain:boolean;notice:string;noticeKind:string;charset:string;fallback:boolean}
export function createFileWorkspace(options:{send:WorkspaceSend;confirm?:WorkspaceConfirm;changed?:(state:WorkspaceState)=>void}){
  const copy=(message:string,values?:MessageValues)=>xpT(message,values)
  const state:WorkspaceState={directory:'',hasListed:false,entries:[],opened:null,draft:'',dirty:false,busy:false,loading:false,uncertain:false,notice:'',noticeKind:'idle',charset:'UTF-8',fallback:false}
  const readFile=async(send:WorkspaceSend,path:string,charset=state.charset):Promise<WorkspaceText>=>charset==='UTF-8'?workspaceText(await send({op:'read',path}),path):workspaceDecoded(await send({op:'get-bytes',path}),path,charset)
  let directoryGeneration=0,fileGeneration=0,reviewPending:(()=>Promise<void>)|null=null
  const emit=()=>options.changed?.({...state,entries:state.entries,opened:state.opened?{...state.opened}:null})
  const note=(text:string,kind='read')=>{state.notice=text;state.noticeKind=kind;emit()}
  const confirmDiscard=async()=>{
    if(!state.dirty)return true
    if(state.busy)return false
    state.busy=true;const token=fileGeneration;emit()
    try{return (await options.confirm?.({title:copy('Discard unsaved changes?'),body:copy('Your draft will be replaced only after the new file or directory is read successfully.'),confirm:copy('Discard draft'),danger:true}))===true&&token===fileGeneration}
    catch{note(copy('Confirmation failed. Your draft is kept.'),'failed');return false}
    finally{state.busy=false;emit()}
  }
  const listReply=async(path:string)=>workspaceListing(await options.send({op:'list',path}),path)
  const refresh=async()=>{
    if(state.busy)return false
    const path=state.directory,token=++directoryGeneration;state.loading=true;emit()
    try{const rows=await listReply(path);if(token!==directoryGeneration||path!==state.directory)return false;state.entries=rows;state.hasListed=true;note(copy('Directory read.'));return true}
    catch{if(token===directoryGeneration)note(copy('Directory could not be verified. Previous records are kept.'),'failed');return false}
    finally{if(token===directoryGeneration){state.loading=false;emit()}}
  }
  const navigate=async(value:string)=>{
    if(state.busy||!await confirmDiscard())return false
    let path:string;try{path=workspacePath(value,true)}catch{note(copy('Invalid account-relative directory.'),'failed');return false}
    const token=++directoryGeneration,editorToken=++fileGeneration;state.loading=true;emit()
    try{const rows=await listReply(path);if(token!==directoryGeneration||editorToken!==fileGeneration)return false;state.directory=path;state.entries=rows;state.hasListed=true;state.opened=null;state.draft='';state.dirty=false;note(copy('Directory read.'));return true}
    catch{if(token===directoryGeneration&&editorToken===fileGeneration)note(copy('Directory could not be verified. Your draft is kept.'),'failed');return false}
    finally{if(token===directoryGeneration){state.loading=false;emit()}}
  }
  const open=async(value:string)=>{
    if(state.busy||!await confirmDiscard())return false
    let path:string;try{path=workspacePath(value)}catch{note(copy('Invalid file path.'),'failed');return false}
    const token=++fileGeneration;++directoryGeneration;state.loading=true;emit()
    try{const file=await readFile(options.send,path);if(token!==fileGeneration)return false;state.opened=file;state.draft=file.content;state.dirty=false;note(copy('File read.'));return true}
    catch(error){if(token===fileGeneration)note(error instanceof Error&&error.message==='charset_mismatch'?copy('This file has bytes outside {charset}. Choose another character set.',{charset:state.charset}):copy('File could not be verified. Your draft is kept.'),'failed');return false}
    finally{if(token===fileGeneration){state.loading=false;emit()}}
  }
  const edit=(content:string)=>{if(state.busy)return;fileGeneration++;state.loading=false;state.draft=content;state.dirty=state.opened?content!==state.opened.content:content!=='';emit()}
  const perform=async(prepare:()=>Promise<WorkspaceRequest|null>,verify:(send:WorkspaceSend,request:WorkspaceRequest,reply:unknown)=>Promise<void>,review:(send:WorkspaceSend,request:WorkspaceRequest)=>Promise<void>,done?:(request:WorkspaceRequest)=>void,messages?:{pending?:string;success?:(request:WorkspaceRequest)=>string;refused?:(error:unknown)=>string|null})=>{
    if(state.busy||state.uncertain)return false
    state.busy=true;state.loading=false;++directoryGeneration;++fileGeneration;emit();let dispatched=false
    try{const body=await prepare();if(!body)return false;reviewPending=()=>review(options.send,body);dispatched=true;if(messages?.pending)note(messages.pending,'loading');const reply=await options.send(body);await verify(options.send,body,reply);done?.(body);reviewPending=null
      try{state.entries=await listReply(state.directory);state.hasListed=true}catch{note(copy('Operation verified; directory refresh failed.'),'read');return true}
      note(messages?.success?.(body)??copy('Operation acknowledged and current state verified.'),'saved');return true
    }catch(error){state.uncertain=dispatched&&workspaceWriteUncertain(error);note(state.uncertain?copy('The write outcome is uncertain. Your draft is kept. Use Refresh or Reload to review current state before another change.'):messages?.refused?.(error)??copy('The operation was refused. Your draft is kept.'),state.uncertain?'uncertain':'failed');if(!dispatched&&error instanceof Error&&error.message==='file_changed_before_save')note(copy('The file changed since it was opened. Your draft and original baseline are kept. Use Reload to explicitly reopen the current file.'),'conflict');if(!dispatched&&error instanceof Error&&error.message==='editor_limit_exceeded')note(copy('Text exceeds the 1 MiB UTF-8 editor limit. Your draft is kept.'),'failed');return false}
    finally{state.busy=false;emit()}
  }
  const save=async()=>{
    const baseline=state.opened?{...state.opened}:null,content=state.draft,charset=state.charset,fallback=state.fallback
    if(!baseline||!state.dirty){note(copy('Open and edit a file first.'),'failed');return false}
    const fits=charset==='UTF-8'||[...content].every(character=>character.codePointAt(0)!<=workspaceCharsetLimit(charset)),kept=fits?charset:'UTF-8'
    if(!fits&&!fallback){note(copy('A character in the draft does not exist in {charset}. Nothing was saved.',{charset}),'failed');return false}
    return perform(async()=>{workspaceTextBytes(content);const current=await readFile(options.send,baseline.path);if(current.content!==baseline.content||current.mtime!==baseline.mtime)throw new Error('file_changed_before_save');return{op:'write',path:baseline.path,content,overwrite:true,mode:0o640,...(charset==='UTF-8'?{}:{to_charset:charset,fallback})}},async(send,body,reply)=>{const ack=workspaceEntry(reply,baseline.path);if(ack.kind!=='file'||ack.mode!==0o640||ack.sizeBytes!==(kept==='UTF-8'?workspaceTextBytes(content):content.length))throw new Error('invalid_write_ack');const observed=await readFile(send,baseline.path,kept);if(observed.content!==content)throw new Error('write_readback_mismatch');state.opened=observed;state.draft=content;state.dirty=false;state.charset=kept},async(send)=>{await readFile(send,baseline.path)})
  }
  const review=async()=>{
    if(state.busy||!state.uncertain||!reviewPending)return false
    state.busy=true;emit()
    try{await reviewPending();state.uncertain=false;reviewPending=null;note(copy('Current state was read. The original write result is still unverified. Your draft and original baseline are kept; reopen explicitly to replace them.'),'reviewed');return true}
    catch{note(copy('Current state could not be verified. Further writes remain locked.'),'uncertain');return false}
    finally{state.busy=false;emit()}
  }
  const install=(file:WorkspaceText)=>{const verified=workspaceText(file,file.path);state.opened=verified;state.draft=verified.content;state.dirty=false;emit()}
  const readAction=async(work:(send:WorkspaceSend)=>Promise<void>)=>{if(state.busy)return false;const fileToken=fileGeneration,directoryToken=directoryGeneration;try{await work(options.send);return true}catch{if(fileToken===fileGeneration&&directoryToken===directoryGeneration)note(copy('The read operation could not be verified.'),'failed');return false}}
  const setCharset=(charset:string,fallback:boolean)=>{state.charset=charset;state.fallback=fallback;emit()}
  return{state,refresh,navigate,open,edit,save,perform,review,confirmDiscard,install,readAction,setCharset}
}

export function workspaceTrash(value:unknown,path?:string):{id:string;originalPath:string;name:string;sizeBytes:number;deletedAt:string}{
  if(!workspaceObject(value)||typeof value.id!=='string'||!/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i.test(value.id)||typeof value.originalPath!=='string'||workspacePath(value.originalPath)!==value.originalPath||(path!==undefined&&value.originalPath!==path)||value.name!==value.originalPath.split('/').at(-1)||typeof value.sizeBytes!=='number'||!Number.isSafeInteger(value.sizeBytes)||value.sizeBytes<0||!workspaceTime(value.deletedAt))throw new Error('invalid_trash_result')
  return value as unknown as {id:string;originalPath:string;name:string;sizeBytes:number;deletedAt:string}
}
export function workspaceTrashList(value:unknown):unknown[]{if(!workspaceObject(value)||!Array.isArray(value.items)||value.items.length>10000)throw new Error('invalid_trash_list');const ids=new Set<string>();for(const raw of value.items){const item=workspaceTrash(raw);if(ids.has(item.id))throw new Error('duplicate_trash_id');ids.add(item.id)}return value.items}

/** Explains a definite move or copy refusal by its stable code; null leaves the generic refusal text. */
export function workspaceRelocateRefusal(error:unknown):string|null{
  const code=workspaceObject(error)?error.code:undefined
  if(code==='VALIDATION'||(error instanceof Error&&['invalid_account_path','destination_inside_source'].includes(error.message)))return xpT('Enter a different path inside your home. It cannot be the item itself or a folder inside it. Nothing was changed.')
  if(code==='CONFLICT')return xpT('Something already exists at that path. Nothing was replaced.')
  if(code==='FORBIDDEN')return xpT('The change was refused: the path leaves your home or crosses a link, the item is a link or special file, or your access does not allow file changes. Nothing was changed.')
  if(code==='NOT_FOUND')return xpT('The item or the destination folder no longer exists. Refresh files to see the current state.')
  if(code==='LIMIT_EXCEEDED')return xpT('This exceeds a file limit: 10000 items or 128 MiB per copy, or your disk quota. Nothing was changed.')
  if(code==='PRECONDITION_FAILED')return xpT('File operations are unavailable on this server. Nothing was changed.')
  return null
}

/** Explains a definite compress or extract refusal by its stable code and reason; null leaves the generic refusal text. */
export function workspaceArchiveRefusal(error:unknown):string|null{
  const failure=workspaceObject(error)?error:{},details=workspaceObject(failure.details)?failure.details:{},code=failure.code
  if(details.reason==='archive_format_unavailable')return xpT('This archive format is not available on this server. Nothing was changed.')
  if(details.reason==='archive_capacity_busy')return xpT('Other archive work is running on this server. Try again shortly. Nothing was changed.')
  if(error instanceof Error&&error.message==='unsupported_archive_name')return xpT('End the archive name in .zip, .tar, .tar.gz, .tar.bz2 or .tar.zst. Nothing was changed.')
  if(code==='VALIDATION'||(error instanceof Error&&['invalid_account_path','destination_inside_source'].includes(error.message)))return xpT('Use a path inside your home, outside the item itself, and a complete, unencrypted zip, tar, tar.gz, tar.bz2, tar.zst, gz, bz2 or zst file. Nothing was changed.')
  if(code==='CONFLICT')return xpT('An item with that name already exists, or the archive repeats a name. Nothing was replaced.')
  if(code==='FORBIDDEN')return xpT('The archive was refused: it holds links, special files or paths that leave the folder, the path crosses a link, or your access does not allow file changes. Nothing was changed.')
  if(code==='NOT_FOUND')return xpT('The item or the destination folder no longer exists. Refresh files to see the current state.')
  if(code==='LIMIT_EXCEEDED')return xpT('This exceeds an archive limit: 10000 items, 512 MiB, expanding more than 250 times, or your disk quota. Nothing was changed.')
  if(code==='PRECONDITION_FAILED')return xpT('File operations are unavailable on this server. Nothing was changed.')
  return null
}

type FileViewEntry={key:string;name:string;path:string;kind:string;sizeBytes:number;mode?:number;mtime:string}
function createFilePresentation(root:HTMLElement,copy:(text:string)=>string,size:(bytes:number)=>string,when:(value:string)=>string,changed?:()=>void){
  const must=(selector:string,tag?:string):HTMLElement=>{
    const found=[...root.querySelectorAll<HTMLElement>(selector)]
    if(found.length!==1||found[0]!.closest('[data-file-manager]')!==root||(tag&&found[0]!.tagName!==tag))throw new Error('invalid_file_presentation')
    return found[0]!
  }
  const all=must('[data-file-select-all]','INPUT') as HTMLInputElement,filter=must('[data-file-filter]','INPUT') as HTMLInputElement
  if(root.querySelectorAll('[data-file-manager-table] thead th').length!==7)throw new Error('invalid_file_headers')
  const count=must('[data-file-selection-count]','OUTPUT'),clear=must('[data-file-selection-clear]','BUTTON') as HTMLButtonElement
  if(all.type!=='checkbox'||filter.type!=='search'||clear.type!=='button')throw new Error('invalid_file_presentation')
  const fields=new Map<string,HTMLElement>(['name','path','kind','size','mode','modified','owner'].map(key=>[key,must('[data-file-detail="'+key+'"]','SPAN')]))
  const bits=[...root.querySelectorAll<HTMLElement>('[data-file-permission-bit]')]
  if(bits.length!==9||new Set(bits.map(bit=>bit.dataset.filePermissionBit)).size!==9||bits.some(bit=>bit.closest('[data-file-manager]')!==root||!/^([0-2])-([0-2])$/.test(bit.dataset.filePermissionBit??'')||bit.tagName!=='SPAN'))throw new Error('invalid_file_permissions_view')
  const noMatches=must('[data-file-filter-empty]'),localStatus=must('[data-file-selection-status]')
  const primary=must('[data-file-detail-primary]','BUTTON') as HTMLButtonElement,secondary=must('[data-file-detail-secondary]','BUTTON') as HTMLButtonElement,copyPath=must('[data-file-copy-path]','BUTTON') as HTMLButtonElement
  if([primary,secondary,copyPath].some(button=>button.type!=='button'))throw new Error('invalid_file_detail_action')
  const browse=root.dataset.fileManager==='browse',username=root.dataset.accountUsername,mode=root.dataset.fileManager
  const editorPanel=browse?must('[data-file-editor-panel]'):undefined,closed=browse?must('[data-file-editor-closed]'):undefined
  const show=browse?must('[data-file-editor-show]','BUTTON') as HTMLButtonElement:undefined,close=browse?must('[data-file-editor-close]','BUTTON') as HTMLButtonElement:undefined
  const uploads=browse?must('[data-file-uploads]','UL'):undefined,uploadsEmpty=browse?must('[data-file-uploads-empty]'):undefined,uploadCount=browse?must('[data-file-upload-count]','OUTPUT'):undefined
  const uploadTemplate=browse?clientTemplate(root,'file-upload-row'):undefined
  const cloneUpload=()=>{const row=cloneClientTemplate(uploadTemplate!,'li',['name','bytes','state','progress','dismiss']);clientTemplateSlot(row,'name','bdi');clientTemplateSlot(row,'bytes','bdi');clientTemplateSlot(row,'state','span');if(clientTemplateSlot(row,'dismiss','button').getAttribute('type')!=='button')throw new Error('invalid_file_upload_dismiss');const progress=clientTemplateSlot(row,'progress','div');if(progress.getAttribute('role')!=='progressbar'||progress.hasAttribute('aria-valuenow'))throw new Error('invalid_file_upload_progress');return row}
  if(browse){if(show!.type!=='button'||close!.type!=='button')throw new Error('invalid_file_editor_view');cloneUpload()}
  const selected=new Set<string>()
  let entries:FileViewEntry[]=[],entriesByKey=new Map<string,FileViewEntry>(),observed=false,locked=true,editorClosed=true,openedPath='',editorState:WorkspaceState|undefined
  const inScope=()=>root.isConnected&&root.dataset.accountUsername===username&&root.dataset.fileManager===mode
  const rows=()=>[...root.querySelectorAll<HTMLElement>('[data-file-key]')].filter(row=>row.closest('[data-file-manager]')===root)
  const current=()=>entries.filter(entry=>selected.has(entry.key))
  const rowFor=(entry:FileViewEntry)=>rows().find(row=>row.dataset.fileKey===entry.key)
  const fullPath=(entry:FileViewEntry)=>root.dataset.accountHome?.startsWith('/')?root.dataset.accountHome.replace(/\/+$/,'')+'/'+entry.path:entry.path
  const forward=(secondaryAction=false)=>{
    if(locked||!inScope())return
    const chosen=current();if(chosen.length!==1)return
    const action=browse?(secondaryAction?'chmod':chosen[0]!.kind==='directory'?'directory':'open'):(secondaryAction?'purge':'restore')
    const button=rowFor(chosen[0]!)?.querySelector<HTMLButtonElement>('[data-file-workspace-action="'+action+'"]')
    if(button&&!button.disabled)button.click()
  }
  const paint=()=>{
    if(!inScope()){selected.clear();entries=[];entriesByKey.clear();observed=false;rows().forEach(row=>{row.hidden=true});uploads?.replaceChildren();if(uploadCount)uploadCount.textContent='0';if(uploadsEmpty)uploadsEmpty.hidden=false}
    const chosen=current(),single=chosen.length===1?chosen[0]:undefined,missing=copy('Unavailable')
    count.textContent=String(chosen.length)
    for(const row of rows()){const checkbox=row.querySelector<HTMLInputElement>('[data-xp-slot="select"]');if(checkbox){checkbox.checked=selected.has(row.dataset.fileKey??'');row.toggleAttribute('data-file-selected',checkbox.checked);checkbox.disabled=locked||!observed||!inScope()}}
    const visible=rows().filter(row=>!row.hidden),selectedVisible=visible.filter(row=>selected.has(row.dataset.fileKey??'')).length
    all.checked=visible.length>0&&selectedVisible===visible.length;all.indeterminate=selectedVisible>0&&selectedVisible<visible.length;all.disabled=locked||!observed||!visible.length||!inScope()
    clear.disabled=locked||!selected.size;filter.disabled=locked||!observed||!inScope()
    const names=chosen.length>1?chosen.slice(0,3).map(entry=>entry.name).join(', ')+(chosen.length>3?'…':''):single?.name??copy('No file selected')
    const values={name:names,path:single?fullPath(single):missing,kind:single?(single.kind==='directory'?copy(msgctxt('file-workspace-client','Folder')):single.kind==='symlink'?copy('Symbolic link'):browse?copy(msgctxt('file-workspace-client','File')):copy('Trashed item')):missing,size:single?size(single.sizeBytes):missing,mode:!single?missing:single.mode===undefined?copy('Not recorded'):single.mode.toString(8).padStart(4,'0'),modified:single?when(single.mtime):missing,owner:missing}
    for(const [key,node] of fields)node.textContent=values[key as keyof typeof values]
    for(const bit of bits){const [who,which]=(bit.dataset.filePermissionBit??'').split('-').map(Number);bit.textContent=single?.mode===undefined?missing:copy((single.mode&(1<<((2-who!)*3+(2-which!))))!==0?'Yes':'No')}
    const action=browse?(single?.kind==='directory'?'directory':'open'):'restore'
    const available=single?rowFor(single)?.querySelector<HTMLButtonElement>('[data-file-workspace-action="'+action+'"]'):undefined
    const second=single?rowFor(single)?.querySelector<HTMLButtonElement>('[data-file-workspace-action="'+(browse?'chmod':'purge')+'"]'):undefined
    primary.textContent=copy(browse?(single?.kind==='directory'?msgctxt('file-workspace-client','Open'):msgctxt('file-workspace-client','Edit')):'Restore')
    secondary.textContent=copy(browse?'Permissions':'Delete for good…')
    primary.disabled=locked||!available||available.disabled;secondary.disabled=locked||!second||second.disabled
    copyPath.disabled=locked||!single||typeof navigator.clipboard?.writeText!=='function'
    noMatches.hidden=!observed||!entries.length||visible.length!==0
    changed?.()
  }
  const editor=()=>{
    if(!browse||!editorState)return
    if(!inScope()){editorPanel!.hidden=true;closed!.hidden=false;show!.disabled=true;close!.disabled=true;return}
    if(editorState.opened?.path!==openedPath){openedPath=editorState.opened?.path??'';editorClosed=!openedPath}
    editorPanel!.hidden=!openedPath||editorClosed;closed!.hidden=!!openedPath&&!editorClosed
    show!.disabled=locked||!openedPath;close!.disabled=locked||!openedPath
  }
  all.addEventListener('change',()=>{if(locked||!inScope())return;for(const row of rows().filter(row=>!row.hidden)){const key=row.dataset.fileKey!;if(all.checked)selected.add(key);else selected.delete(key)}paint()})
  clear.addEventListener('click',()=>{selected.clear();paint()})
  filter.addEventListener('input',()=>{if(locked||!inScope())return;selected.clear();const term=filter.value.toLowerCase();for(const row of rows()){const entry=entriesByKey.get(row.dataset.fileKey??'');row.hidden=!!entry&&!((entry.name+' '+entry.path).toLowerCase().includes(term))}paint()})
  primary.addEventListener('click',()=>forward());secondary.addEventListener('click',()=>forward(true))
  copyPath.addEventListener('click',()=>{const chosen=current();if(locked||!inScope()||chosen.length!==1||typeof navigator.clipboard?.writeText!=='function')return;void navigator.clipboard.writeText(fullPath(chosen[0]!)).then(()=>{if(inScope()){localStatus.hidden=false;localStatus.textContent=copy('Path copied.')}}).catch(()=>{if(inScope()){localStatus.hidden=false;localStatus.textContent=copy('Path could not be copied.')}})})
  show?.addEventListener('click',()=>{if(!locked&&inScope()&&openedPath){editorClosed=false;editor();root.querySelector<HTMLTextAreaElement>('#jailed-code-editor')?.focus()}})
  close?.addEventListener('click',()=>{if(!locked){editorClosed=true;editor();show?.focus()}})
  return{
    reset:(records:FileViewEntry[],known:boolean)=>{entries=records;entriesByKey=new Map(records.map(entry=>[entry.key,entry]));observed=known;selected.clear();filter.value='';localStatus.hidden=true;for(const row of rows()){row.hidden=false;const input=row.querySelector<HTMLInputElement>('[data-xp-slot="select"]');input?.addEventListener('change',event=>{event.stopPropagation();const key=row.dataset.fileKey;if(!key||locked||!inScope()){paint();return}if(input.checked)selected.add(key);else selected.delete(key);paint()})}paint()},
    sync:(value:boolean,state?:WorkspaceState)=>{locked=value;if(state)editorState=state;paint();editor()},
    selection:()=>current().map(entry=>({path:entry.path,kind:entry.kind})),
    openEditor:()=>{if(inScope()&&openedPath){editorClosed=false;editor();root.querySelector<HTMLTextAreaElement>('#jailed-code-editor')?.focus()}},
    upload:(name:string,bytes:number)=>{const row=cloneUpload();clientTemplateSlot(row,'name').textContent=name;clientTemplateSlot(row,'bytes').textContent=size(bytes);const dismiss=clientTemplateSlot(row,'dismiss','button') as HTMLButtonElement;dismiss.setAttribute('aria-label',copy('Close'));dismiss.textContent='×';dismiss.addEventListener('click',()=>{if(dismiss.disabled||!inScope())return;row.remove();uploadCount!.textContent=String(uploads!.children.length)});uploads!.append(row);uploadCount!.textContent=String(uploads!.children.length);uploadsEmpty!.hidden=true;return row},
    uploadState:(row:HTMLElement,state:string,pending=false)=>{if(!inScope()||!uploads?.contains(row))return;clientTemplateSlot(row,'state','span').textContent=copy(state);const progress=clientTemplateSlot(row,'progress','div');progress.hidden=!pending;progress.setAttribute('aria-label',copy('Uploads'));progress.setAttribute('aria-valuetext',copy(state));const dismiss=clientTemplateSlot(row,'dismiss','button') as HTMLButtonElement;const blocked=pending||state==='Upload outcome uncertain';if(blocked)dismiss.setAttribute('data-capability-unavailable','true');else dismiss.removeAttribute('data-capability-unavailable');dismiss.disabled=blocked}
  }
}

function fileWorkspaceTemplates(root:HTMLElement,trash:boolean){
  const row=clientTemplate(root,trash?'trash-row':'file-row')
  const action=clientTemplate(root,trash?'trash-action':'file-action')
  const empty=trash?undefined:clientTemplate(root,'file-empty-row')
  const purge=trash?clientTemplate(root,'trash-purge-action'):undefined
  const cloneRow=()=>{
    const element=cloneClientTemplate(row,'tr',['select','name','kind','size','mode','modified','owner','actions'])
    if(element.children.length!==7||clientTemplateSlot(element,'select','input').getAttribute('type')!=='checkbox')throw new Error('invalid_file_row_template')
    for(const name of ['name','size','mode'])clientTemplateSlot(element,name,'bdi')
    clientTemplateSlot(element,'owner','span');clientTemplateSlot(element,'kind','span')
    clientTemplateSlot(element,'modified','time');clientTemplateSlot(element,'actions','td')
    for(const [name,index] of [['select',0],['name',1],['kind',1],['size',2],['modified',3],['mode',4],['owner',5],['actions',6]] as const)if(clientTemplateSlot(element,name).closest('td')!==element.children[index])throw new Error('invalid_file_column_template')
    if(element.querySelector('[data-xp-slot="path"]'))clientTemplateSlot(element,'path','bdi')
    return element
  }
  const cloneAction=(purging=false)=>{
    const element=cloneClientTemplate(purging?purge!:action,'button',['label']) as HTMLButtonElement
    if(element.getAttribute('type')!=='button')throw new Error('invalid_file_action_template')
    return element
  }
  const cloneEmpty=()=>{
    const element=cloneClientTemplate(empty!,'tr',['message'])
    if(clientTemplateSlot(element,'message','td').getAttribute('colspan')!=='7')throw new Error('invalid_file_empty_template')
    return element
  }
  cloneRow();cloneAction();if(trash)cloneAction(true);else cloneEmpty()
  return{cloneRow,cloneAction,cloneEmpty}
}

function bindFileWorkspace(askDialog?:WorkspaceConfirm):void{
  document.querySelectorAll<HTMLElement>('[data-file-manager="browse"]').forEach(root=>{
    if(root.dataset.fileWorkspaceBound==='true')return
    root.dataset.fileWorkspaceBound='true'
    const copy=(message: string, values?: MessageValues) => xpT(message, values)
    const denied='[data-wiring="soon"],[data-wiring="unavailable"],[data-readonly="true"],[data-read-only="true"],[data-capability-unavailable],[aria-disabled="true"],fieldset:disabled'
    const charset=root.querySelector<HTMLSelectElement>('[data-editor-charset]'),fallback=root.querySelector<HTMLInputElement>('[data-editor-fallback]')
    const username=root.dataset.accountUsername??'',editor=root.querySelector<HTMLTextAreaElement>('#jailed-code-editor'),tbody=root.querySelector<HTMLTableSectionElement>('[data-file-manager-table] tbody'),status=root.querySelector<HTMLElement>('[data-file-status]')
    const transport=(window as Window&{xpanelSessionRequest?:(method:string,path:string,body:unknown)=>Promise<unknown>}).xpanelSessionRequest
    if(!editor||!tbody||!status)return
    const current=root.querySelector<HTMLElement>('[data-file-current-path]'),selected=root.querySelector<HTMLElement>('[data-file-selected-path]')
    const eligible=()=>root.isConnected&&root.dataset.fileManager==='browse'&&!root.closest(denied)&&root.dataset.accountUsername===username&&/^[a-z][a-z0-9]{0,15}$/.test(username)
    if(!eligible()||typeof transport!=='function'){root.querySelectorAll<HTMLButtonElement|HTMLInputElement|HTMLTextAreaElement>('button,input,textarea').forEach(node=>{node.disabled=true});status.hidden=false;status.dataset.state='unavailable';status.textContent=copy('File operations are unavailable.');return}
    let templates:ReturnType<typeof fileWorkspaceTemplates>,presentation:ReturnType<typeof createFilePresentation>
    try{templates=fileWorkspaceTemplates(root,false)}catch{root.querySelectorAll<HTMLButtonElement|HTMLInputElement|HTMLTextAreaElement>('button,input,textarea').forEach(node=>{node.disabled=true});status.hidden=false;status.dataset.state='unavailable';status.textContent=copy('File operations are unavailable.');return}
    const send:WorkspaceSend=body=>{if(!eligible())return Promise.reject(Object.assign(new Error('workspace_context_changed'),{stateChanged:false}));return transport('POST','/api/accounts/'+encodeURIComponent(username)+'/files',body)}
    let renderedEntries:WorkspaceEntry[]|null=null,renderedRead=false
    const size=(bytes:number)=> formatClientBytes(bytes)
    const when=(value:string)=>formatDisplayDateTime(value)
    // The approved design places Copy, Move, Compress and Extract in a selection toolbar, which a theme may render beside this root; one browse root owns them.
    const relocators=document.querySelectorAll('[data-file-manager="browse"]').length===1?[...document.querySelectorAll<HTMLButtonElement>('[data-file-selection-action]')].filter(button=>button.type==='button'&&['copy','move','compress','extract'].includes(button.dataset.fileSelectionAction??'')):[]
    const archiveFile=/[.](?:zip|tar|tgz|tbz2|tzst|gz|bz2|zst)$/i
    let latest:WorkspaceState|undefined
    // Compress takes the whole selection of the open folder, as cPanel does; the other actions take exactly one item.
    const syncRelocators=()=>{const chosen=latest?presentation.selection():[],one=chosen.length===1?chosen[0]!:null;for(const button of relocators){const action=button.dataset.fileSelectionAction;button.disabled=!latest||!!button.closest(denied)||button.hasAttribute('data-capability-unavailable')||latest.busy||latest.loading||latest.uncertain||!eligible()||(action==='compress'?!chosen.length||chosen.some(item=>item.kind==='symlink'):!one||one.kind==='symlink'||(action==='extract'&&(one.kind!=='file'||!archiveFile.test(one.path))))}}
    try{presentation=createFilePresentation(root,copy,size,when,syncRelocators)}catch{root.querySelectorAll<HTMLButtonElement|HTMLInputElement|HTMLTextAreaElement>('button,input,textarea').forEach(node=>{node.disabled=true});status.hidden=false;status.dataset.state='unavailable';status.textContent=copy('File operations are unavailable.');return}
    const actionButton=(parent:HTMLElement,label:string,kind:string,path:string,action:()=>void)=>{const button=templates.cloneAction();button.dataset.fileWorkspaceAction=kind;button.dataset.path=path;clientTemplateSlot(button,'label').textContent=label;button.addEventListener('click',event=>{event.stopPropagation();if(button.disabled||!eligible())return;action()});parent.appendChild(button);return button}
    const paint=(entries:WorkspaceEntry[],observed:boolean)=>{
      tbody.textContent=''
      for(const entry of entries){
        const row=templates.cloneRow();row.dataset.filePath=entry.path;row.dataset.fileKind=entry.kind;row.dataset.fileKey=entry.path;clientTemplateSlot(row,'select','input').setAttribute('aria-label',entry.name);clientTemplateSlot(row,'owner','span').textContent=copy('Unavailable')
        clientTemplateSlot(row,'name').textContent=entry.name
        if(row.querySelector('[data-xp-slot="path"]'))clientTemplateSlot(row,'path').textContent=entry.path
        clientTemplateSlot(row,'kind').textContent=entry.kind==='directory'?copy(msgctxt('file-workspace-client', 'Folder')):entry.kind==='symlink'?copy('Symbolic link'):copy(msgctxt('file-workspace-client', 'File'))
        clientTemplateSlot(row,'size').textContent=size(entry.sizeBytes);clientTemplateSlot(row,'mode').textContent=entry.mode.toString(8).padStart(4,'0')
        const modifiedTime=clientTemplateSlot(row,'modified','time') as HTMLTimeElement;modifiedTime.dateTime=entry.mtime;modifiedTime.textContent=when(entry.mtime)
        const actions=clientTemplateSlot(row,'actions','td')
        if(entry.kind==='symlink'){actions.textContent=copy('Link actions are unavailable.')}
        else{
          actionButton(actions,entry.kind==='directory'?copy(msgctxt('file-workspace-client', 'Open')):copy(msgctxt('file-workspace-client', 'Edit')),entry.kind==='directory'?'directory':'open',entry.path,()=>{if(controller.state.uncertain){void controller.review();return}if(entry.kind==='directory')void controller.navigate(entry.path);else void controller.open(entry.path).then(ok=>{if(ok)presentation.openEditor()})})
          if(entry.kind==='file')actionButton(actions,copy('Download'),'download',entry.path,()=>{void controller.readAction(async request=>{const bytes=workspaceBinary(await request({op:'get-bytes',path:entry.path}),entry.path),url=URL.createObjectURL(new Blob([Uint8Array.from(bytes)]));try{const link=document.createElement('a');link.href=url;link.download=entry.name;link.click()}finally{URL.revokeObjectURL(url)}})})
          actionButton(actions,copy('Permissions'),'chmod',entry.path,()=>{void (async()=>{
            if(controller.state.busy||controller.state.uncertain||!eligible())return
            const ceiling=entry.kind==='directory'?0o750:0o640
            // The entry's own mode, not the page default: a 0750 folder is offered 0750.
            const suggestion=entry.mode.toString(8).padStart(4,'0')
            const raw=await askDialog?.({title:copy('Change permissions'),body:copy('Maximum 0640 for files and 0750 for folders; world-writable modes are refused.'),code:entry.path,input:true,label:copy('Permissions (octal)'),value:suggestion,preserveWhitespace:true,confirm:copy('Apply permissions')})
            if(typeof raw!=='string')return
            let mode:number
            try{mode=workspaceMode(raw,ceiling)}catch{status.hidden=false;status.dataset.state='failed';status.setAttribute('role','alert');status.textContent=copy('Use an octal mode within the allowed ceiling (0640 file / 0750 folder); no change was made.');return}
            const parent=entry.path.split('/').slice(0,-1).join('/')
            await controller.perform(async()=>({op:'chmod',path:entry.path,mode}),async(request,body,ack)=>{const changed=workspaceEntry(ack,entry.path);if(changed.mode!==mode)throw new Error('invalid_chmod_ack');const rows=workspaceListing(await request({op:'list',path:parent}),parent);const observed=rows.find(row=>row.path===entry.path);if(!observed||observed.mode!==mode)throw new Error('chmod_not_observed')},async request=>{workspaceListing(await request({op:'list',path:parent}),parent)})
          })()})
          actionButton(actions,copy(msgctxt('file-workspace-client', 'Move to trash')),'trash',entry.path,()=>{void controller.perform(async()=>{const ok=await askDialog?.({title:copy(msgctxt('file-workspace-client', 'Move to trash')),body:entry.path,confirm:copy(msgctxt('file-workspace-client', 'Move to trash')),danger:true});return ok===true?{op:'trash',path:entry.path}:null},async(request,body,result)=>{workspaceTrash(result,entry.path);const rows=workspaceListing(await request({op:'list',path:entry.path.split('/').slice(0,-1).join('/')}),entry.path.split('/').slice(0,-1).join('/'));if(rows.some(item=>item.path===entry.path))throw new Error('trash_not_observed')},async request=>{workspaceListing(await request({op:'list',path:entry.path.split('/').slice(0,-1).join('/')}),entry.path.split('/').slice(0,-1).join('/'))})})
        }
        tbody.appendChild(row)
      }
      if(!entries.length){const row=templates.cloneEmpty();clientTemplateSlot(row,'message').textContent=observed?copy('This directory is empty.'):copy('Directory contents have not been read.');tbody.appendChild(row)}
      presentation.reset(entries.map(entry=>({...entry,key:entry.path})),observed)
    }
    const render=(state:WorkspaceState)=>{
      latest=state
      root.setAttribute('aria-busy',String(state.busy));root.dataset.fileLoading=String(state.loading);root.dataset.fileUncertain=String(state.uncertain);root.dataset.fileRead=String(state.hasListed)
      if(editor.value!==state.draft)editor.value=state.draft
      editor.readOnly=state.busy||!eligible();editor.dataset.editorPath=state.opened?.path??''
      if(charset){charset.value=state.charset;charset.disabled=state.busy||!eligible()}
      if(fallback){fallback.checked=state.fallback;fallback.disabled=state.busy||!eligible()||state.charset==='UTF-8'}
      if(current)current.textContent=state.directory||'.'
      if(selected)selected.textContent=state.opened?.path??copy('No file selected')
      if(renderedEntries!==state.entries||renderedRead!==state.hasListed){renderedEntries=state.entries;renderedRead=state.hasListed;paint(state.entries,state.hasListed)}
      root.querySelectorAll<HTMLButtonElement>('button').forEach(button=>{const action=button.dataset.action||button.dataset.fileWorkspaceAction;const review=action==='refresh-files'||action==='reload-file';button.disabled=!!button.closest(denied)||state.busy||!eligible()||(state.uncertain&&!review&&action!=='download')||(action==='save-file'&&(!state.opened||!state.dirty))||(action==='reload-file'&&!state.opened&&!state.uncertain)||(action==='parent-directory'&&state.directory==='')})
      presentation.sync(state.busy||state.loading||state.uncertain||!eligible(),state)
      syncRelocators()
      status.hidden=!state.notice;status.dataset.state=state.noticeKind;status.setAttribute('role',state.noticeKind==='failed'||state.noticeKind==='uncertain'?'alert':'status');status.textContent=state.notice
    }
    const controller=createFileWorkspace({send,confirm:askDialog,changed:render})
    editor.addEventListener('input',()=>{if(eligible())controller.edit(editor.value)})
    charset?.addEventListener('change',()=>{if(!eligible())return;controller.setCharset(charset.value,fallback?.checked===true);if(controller.state.opened&&!controller.state.dirty)void controller.open(controller.state.opened.path)})
    fallback?.addEventListener('change',()=>{if(eligible())controller.setCharset(controller.state.charset,fallback.checked)})
    root.querySelector<HTMLButtonElement>('[data-action="save-file"]')?.addEventListener('click',()=>{if(eligible())void controller.save()})
    root.querySelector<HTMLButtonElement>('[data-action="refresh-files"]')?.addEventListener('click',()=>{if(eligible())void(controller.state.uncertain?controller.review():controller.refresh())})
    root.querySelector<HTMLButtonElement>('[data-action="reload-file"]')?.addEventListener('click',()=>{if(!eligible())return;if(controller.state.uncertain){void controller.review();return}if(controller.state.opened)void controller.open(controller.state.opened.path)})
    root.querySelector<HTMLButtonElement>('[data-action="parent-directory"]')?.addEventListener('click',()=>{if(eligible())void controller.navigate(controller.state.directory.split('/').slice(0,-1).join('/'))})
    const create=async(kind:'file'|'directory')=>{
      if(!eligible()||controller.state.busy||controller.state.uncertain)return
      const directory=controller.state.directory
      if(kind==='file'&&!await controller.confirmDiscard())return
      let created:WorkspaceText|null=null
      await controller.perform(async()=>{const name=await askDialog?.({title:kind==='file'?copy('New file'):copy('New folder'),input:true,preserveWhitespace:true,label:copy('Name'),confirm:copy('Create')});if(typeof name!=='string')return null;const path=workspacePath((directory?directory+'/':'')+workspaceLeaf(name));return kind==='file'?{op:'write',path,content:'',overwrite:false,mode:0o640}:{op:'mkdir',path,mode:0o750}},async(request,body,result)=>{const path=body.path as string,entry=workspaceEntry(result,path);if(entry.kind!==kind||entry.mode!==(kind==='file'?0o640:0o750)||entry.sizeBytes!==0)throw new Error('invalid_create_ack');if(kind==='file'){created=workspaceText(await request({op:'read',path}),path);if(created.content!=='')throw new Error('new_file_readback_mismatch')}else{const rows=workspaceListing(await request({op:'list',path:directory}),directory);if(!rows.some(row=>row.path===path&&row.kind==='directory'))throw new Error('new_directory_not_observed')}},async(request,body)=>{const path=body.path as string;if(kind==='file')workspaceText(await request({op:'read',path}),path);else workspaceListing(await request({op:'list',path:directory}),directory)},()=>{if(created)controller.install(created)})
    }
    root.querySelector<HTMLButtonElement>('[data-action="new-file"]')?.addEventListener('click',event=>{event.stopPropagation();void create('file')})
    root.querySelector<HTMLButtonElement>('[data-action="new-folder"]')?.addEventListener('click',event=>{event.stopPropagation();void create('directory')})
    root.querySelector<HTMLButtonElement>('[data-action="empty-trash"]')?.addEventListener('click',event=>{event.stopPropagation();if(!eligible())return;void controller.perform(async()=>{const ok=await askDialog?.({title:copy('Empty trash'),body:copy('Trash items will be deleted permanently.'),confirm:copy('Delete permanently'),danger:true});return ok===true?{op:'empty-trash'}:null},async(request,body,result)=>{if(!workspaceObject(result)||typeof result.removed!=='number'||!Number.isSafeInteger(result.removed)||result.removed<0||result.removed>10000)throw new Error('invalid_empty_trash_ack');if(workspaceTrashList(await request({op:'list-trash'})).length)throw new Error('trash_not_empty')},async request=>{workspaceTrashList(await request({op:'list-trash'}))})})
    const relocate=async(kind:'copy'|'move')=>{
      const chosen=presentation.selection()
      if(!eligible()||controller.state.busy||controller.state.uncertain||chosen.length!==1||chosen[0]!.kind==='symlink')return
      const source=chosen[0]!.path,sourceKind=chosen[0]!.kind,home=(root.dataset.accountHome??'').replace(/\/+$/,'')
      const listed=async(request:WorkspaceSend,path:string)=>{const parent=path.split('/').slice(0,-1).join('/');return workspaceListing(await request({op:'list',path:parent}),parent)}
      await controller.perform(async()=>{
        const raw=await askDialog?.({title:kind==='copy'?copy('Copy'):copy('Move or rename'),body:source+' — '+(kind==='copy'?copy('Enter the full path for the copy inside your home. An existing item is never replaced.'):copy('Enter the new path inside your home; change only the name to rename. An existing item is never replaced.')),input:true,label:copy('Destination path'),value:source,preserveWhitespace:true,confirm:kind==='copy'?copy('Copy'):copy('Move')})
        if(typeof raw!=='string')return null
        // The location bar shows the home prefix, so a pasted absolute path inside the home is accepted.
        const destination=workspacePath(home.startsWith('/')&&raw.startsWith(home+'/')?raw.slice(home.length+1):raw)
        if(destination===source||destination.startsWith(source+'/'))throw new Error('destination_inside_source')
        return{op:kind,path:source,destination}
      },async(request,body,reply)=>{
        const destination=body.destination as string
        if(workspaceEntry(reply,destination).kind!==sourceKind)throw new Error('invalid_relocate_ack')
        if(!(await listed(request,destination)).some(row=>row.path===destination&&row.kind===sourceKind))throw new Error('relocate_not_observed')
        if(kind==='move'&&(await listed(request,source)).some(row=>row.path===source))throw new Error('move_source_still_present')
      },async(request,body)=>{await listed(request,body.destination as string);await listed(request,source)},undefined,{
        pending:kind==='copy'?copy('Copying. The result is shown only after it is read back.'):copy('Moving. The result is shown only after it is read back.'),
        success:body=>kind==='copy'?copy('Copied to {path}. The folder was read back.',{path:String(body.destination)}):copy('Moved to {path}. The folder was read back.',{path:String(body.destination)}),
        refused:workspaceRelocateRefusal,
      })
    }
    const archive=async(kind:'compress'|'extract')=>{
      const chosen=presentation.selection()
      if(!eligible()||controller.state.busy||controller.state.uncertain||!chosen.length||(kind==='extract'&&chosen.length!==1)||chosen.some(item=>item.kind==='symlink'))return
      const sources=chosen.map(item=>item.path),source=sources[0]!,home=(root.dataset.accountHome??'').replace(/\/+$/,'')
      const named=sources.length>3?sources.slice(0,3).join(', ')+'…':sources.join(', ')
      const folder=async(request:WorkspaceSend,path:string)=>workspaceListing(await request({op:'list',path}),path)
      const parent=(path:string)=>path.split('/').slice(0,-1).join('/')
      let extracted=0
      const bar=root.querySelector<HTMLProgressElement>('[data-file-archive-progress]')
      await controller.perform(async()=>{
        const raw=await askDialog?.(kind==='compress'
          ?{title:copy('Compress'),body:named+' — '+copy('Enter the archive path inside your home. Its ending sets the format: .zip, .tar, .tar.gz, .tar.bz2 or .tar.zst. An existing item is never replaced.'),input:true,label:copy('Archive path'),value:source+'.zip',preserveWhitespace:true,confirm:copy('Compress')}
          :{title:copy('Extract'),body:source+' — '+copy('Enter the folder to extract into, inside your home. Leave it empty for your home folder. Existing items are never replaced.'),input:true,label:copy('Destination folder'),value:parent(source),preserveWhitespace:true,confirm:copy('Extract')})
        if(typeof raw!=='string')return null
        // The location bar shows the home prefix, so a pasted absolute path inside the home is accepted.
        const relative=home.startsWith('/')&&(raw===home||raw.startsWith(home+'/'))?raw.slice(home.length+1):raw
        const destination=workspacePath(relative,kind==='extract')
        if(bar)bar.hidden=false
        if(kind==='extract')return{op:kind,path:source,destination}
        if(sources.some(item=>destination===item||destination.startsWith(item+'/')))throw new Error('destination_inside_source')
        if(!/[.](?:zip|tar|tar[.]gz|tgz|tar[.]bz2|tbz2|tar[.]zst|tzst)$/i.test(destination))throw new Error('unsupported_archive_name')
        return{op:kind,paths:sources,destination}
      },async(request,body,reply)=>{
        const destination=body.destination as string
        if(kind==='compress'){
          if(workspaceEntry(reply,destination).kind!=='file')throw new Error('invalid_archive_ack')
          if(!(await folder(request,parent(destination))).some(row=>row.path===destination&&row.kind==='file'))throw new Error('archive_not_observed')
          return
        }
        if(!workspaceObject(reply)||reply.destination!==destination||typeof reply.entries!=='number'||!Number.isSafeInteger(reply.entries)||reply.entries<0||typeof reply.bytes!=='number'||!Number.isSafeInteger(reply.bytes)||reply.bytes<0)throw new Error('invalid_extract_ack')
        extracted=reply.entries
        await folder(request,destination)
      },async(request,body)=>{const destination=body.destination as string;await folder(request,kind==='compress'?parent(destination):destination)},undefined,{
        pending:kind==='compress'?copy('Compressing. The archive is shown only after it is read back.'):copy('Extracting. The result is shown only after the folder is read back.'),
        success:body=>kind==='compress'?copy('Compressed into {path}. The folder was read back.',{path:String(body.destination)}):copy('Extracted {count, plural, one {# item} other {# items}} into {path}. The folder was read back.',{count:extracted,path:String(body.destination)||home}),
        refused:workspaceArchiveRefusal,
      }).finally(()=>{if(bar)bar.hidden=true})
    }
    for(const button of relocators)button.addEventListener('click',event=>{event.stopPropagation();const action=button.dataset.fileSelectionAction;if(button.disabled||button.closest(denied)||!eligible())return;if(action==='compress'||action==='extract')void archive(action);else void relocate(action==='copy'?'copy':'move')})
    const picker=root.querySelector<HTMLInputElement>('[data-file-upload]');let uploadDirectory:string|null=null
    const enqueueUpload=(file:File,directory:string)=>{const upload=presentation.upload(file.name,file.size);presentation.uploadState(upload,'Reading upload',true);void controller.perform(async()=>{const path=workspacePath((directory?directory+'/':'')+workspaceLeaf(file.name));if(!Number.isSafeInteger(file.size)||file.size>WORKSPACE_BINARY_BYTES)throw new Error('binary_limit_exceeded');const buffer=await file.arrayBuffer();if(buffer.byteLength!==file.size)throw new Error('upload_size_changed');const bytes=new Uint8Array(buffer);let binary='';for(let offset=0;offset<bytes.length;offset+=0x8000)binary+=String.fromCharCode(...bytes.subarray(offset,offset+0x8000));presentation.uploadState(upload,'Sending upload',true);return{op:'put-bytes',path,contentBase64:btoa(binary),overwrite:false,mode:0o640}},async(request,body,result)=>{presentation.uploadState(upload,'Verifying upload',true);const path=body.path as string,entry=workspaceEntry(result,path),bytes=workspaceBinary(await request({op:'get-bytes',path}),path);if(entry.kind!=='file'||entry.mode!==0o640||entry.sizeBytes!==file.size||bytes.length!==file.size)throw new Error('invalid_upload_ack');let binary='';for(let offset=0;offset<bytes.length;offset+=0x8000)binary+=String.fromCharCode(...bytes.subarray(offset,offset+0x8000));if(btoa(binary)!==body.contentBase64)throw new Error('upload_readback_mismatch')},async(request,body)=>{workspaceBinary(await request({op:'get-bytes',path:body.path}),body.path as string)}).then(ok=>{presentation.uploadState(upload,ok?'Upload confirmed':controller.state.uncertain?'Upload outcome uncertain':'Upload failed')})}
    root.querySelector<HTMLButtonElement>('[data-action="upload-file"]')?.addEventListener('click',()=>{if(!eligible()||controller.state.busy||controller.state.uncertain||!picker)return;uploadDirectory=controller.state.directory;picker.click()})
    picker?.addEventListener('change',()=>{const file=picker.files?.[0],directory=uploadDirectory;picker.value='';uploadDirectory=null;if(!file||directory===null||!eligible()||controller.state.busy||controller.state.uncertain)return;enqueueUpload(file,directory)})
    root.addEventListener('xpanel:files-dropped',event=>{const detail=(event as CustomEvent<{files?:File[]}>).detail;const file=Array.isArray(detail?.files)?detail.files[0]:undefined;if(!file||!eligible()||controller.state.busy||controller.state.uncertain)return;event.preventDefault();enqueueUpload(file,controller.state.directory)})
    window.addEventListener('beforeunload',event=>{if(controller.state.dirty||controller.state.uncertain){event.preventDefault();event.returnValue=''}})
    render(controller.state);void controller.refresh()
  })
}

function bindTrashWorkspace(askDialog?:WorkspaceConfirm):void{
  document.querySelectorAll<HTMLElement>('[data-file-manager="trash"]').forEach(root=>{
    if(root.dataset.fileTrashBound==='true')return
    root.dataset.fileTrashBound='true'
    const copy=(message: string, values?: MessageValues) => xpT(message, values)
    const denied='[data-wiring="soon"],[data-wiring="unavailable"],[data-readonly="true"],[data-read-only="true"],[data-capability-unavailable],[aria-disabled="true"],fieldset:disabled'
    const username=root.dataset.accountUsername??''
    const tbody=root.querySelector<HTMLTableSectionElement>('[data-file-manager-table] tbody'),status=root.querySelector<HTMLElement>('[data-file-status]')
    const transport=(window as Window&{xpanelSessionRequest?:(method:string,path:string,body:unknown)=>Promise<unknown>}).xpanelSessionRequest
    if(!tbody||!status)return
    const eligible=()=>root.isConnected&&root.dataset.fileManager==='trash'&&!root.closest(denied)&&root.dataset.accountUsername===username&&/^[a-z][a-z0-9]{0,15}$/.test(username)
    const disable=()=>root.querySelectorAll<HTMLButtonElement|HTMLInputElement|HTMLTextAreaElement>('button,input,textarea').forEach(node=>{node.disabled=true})
    if(!eligible()||typeof transport!=='function'){disable();status.hidden=false;status.dataset.state='unavailable';status.textContent=copy('Trash operations are unavailable.');return}
    let templates:ReturnType<typeof fileWorkspaceTemplates>,presentation:ReturnType<typeof createFilePresentation>
    const table=tbody.closest<HTMLElement>('[data-file-table-wrap]')
    try{if(!table||!root.contains(table))throw new Error('file_table_unavailable');templates=fileWorkspaceTemplates(root,true)}catch{disable();status.hidden=false;status.dataset.state='unavailable';status.textContent=copy('Trash operations are unavailable.');return}
    const send:WorkspaceSend=body=>{if(!eligible())return Promise.reject(Object.assign(new Error('workspace_context_changed'),{stateChanged:false}));return transport('POST','/api/accounts/'+encodeURIComponent(username)+'/files',body)}
    const size=(bytes:number)=> formatClientBytes(bytes)
    const when=(value:string)=>formatDisplayDateTime(value)
    try{presentation=createFilePresentation(root,copy,size,when)}catch{disable();status.hidden=false;status.dataset.state='unavailable';status.textContent=copy('Trash operations are unavailable.');return}
    let busy=false,uncertain=false
    const setStatus=(text:string,kind:string)=>{status.hidden=!text;status.dataset.state=kind;status.setAttribute('role',kind==='failed'||kind==='uncertain'?'alert':'status');status.textContent=text}
    const sync=()=>{root.setAttribute('aria-busy',String(busy));root.dataset.fileUncertain=String(uncertain);root.querySelectorAll<HTMLButtonElement>('button').forEach(button=>{const review=button.dataset.action==='refresh-files';button.disabled=!!button.closest(denied)||busy||!eligible()||(uncertain&&!review)});presentation.sync(busy||uncertain||!eligible())}
    const empty=root.querySelector<HTMLElement>('[data-trash-empty]')
    const paint=(items:{id:string;originalPath:string;name:string;sizeBytes:number;deletedAt:string}[])=>{
      tbody.textContent=''
      // An observed empty read swaps the table for the approved empty-state block.
      if(empty)empty.hidden=items.length>0
      if(table)table.hidden=!items.length
      for(const item of items){
        const row=templates.cloneRow();row.dataset.filePath=item.originalPath;row.dataset.trashId=item.id;row.dataset.fileKey=item.id;clientTemplateSlot(row,'select','input').setAttribute('aria-label',item.originalPath);clientTemplateSlot(row,'owner','span').textContent=copy('Unavailable')
        clientTemplateSlot(row,'name').textContent=item.originalPath;clientTemplateSlot(row,'kind').textContent=copy('Trashed item');clientTemplateSlot(row,'size').textContent=size(item.sizeBytes);clientTemplateSlot(row,'mode').textContent=copy('Not recorded')
        const deletedTime=clientTemplateSlot(row,'modified','time') as HTMLTimeElement;deletedTime.dateTime=item.deletedAt;deletedTime.textContent=when(item.deletedAt)
        const actions=clientTemplateSlot(row,'actions','td')
        const restore=templates.cloneAction();restore.dataset.fileWorkspaceAction='restore';restore.dataset.path=item.originalPath;clientTemplateSlot(restore,'label').textContent=copy('Restore')
        restore.addEventListener('click',event=>{event.stopPropagation();if(restore.disabled||!eligible())return;void restoreItem(item)})
        const purge=templates.cloneAction(true);purge.dataset.fileWorkspaceAction='purge';purge.dataset.path=item.originalPath;clientTemplateSlot(purge,'label').textContent=copy('Delete for good…');purge.setAttribute('aria-label',copy('Delete {path} for good',{path:item.originalPath}))
        purge.addEventListener('click',event=>{event.stopPropagation();if(purge.disabled||!eligible())return;void purgeItem(item)})
        actions.append(restore,purge);tbody.appendChild(row)
      }
      presentation.reset(items.map(item=>({key:item.id,name:item.name,path:item.originalPath,kind:'trash',sizeBytes:item.sizeBytes,mtime:item.deletedAt})),true)
    }
    const read=async()=>{paint(workspaceTrashList(await send({op:'list-trash'})) as {id:string;originalPath:string;name:string;sizeBytes:number;deletedAt:string}[])}
    const load=async()=>{
      if(busy)return
      busy=true;root.dataset.fileLoading='true';setStatus(copy('Reading trash items…'),'loading');sync()
      try{await read();setStatus(copy('Trash metadata read. Deletion is metadata only until the native helper confirms removal.'),'read')}
      catch{setStatus(copy('Trash metadata could not be read.'),'failed')}
      finally{busy=false;root.dataset.fileLoading='false';sync()}
    }
    const run=async(prepare:()=>Promise<WorkspaceRequest|null>,verify:(request:WorkspaceSend,reply:unknown)=>Promise<void>,review:(request:WorkspaceSend)=>Promise<void>)=>{
      if(busy||uncertain||!eligible())return false
      busy=true;sync();let dispatched=false
      try{
        const body=await prepare();if(!body)return false
        dispatched=true;const reply=await send(body);await verify(send,reply)
        await read().catch(()=>undefined)
        setStatus(copy('Operation acknowledged and current state verified.'),'saved')
        return true
      }catch(error){
        uncertain=dispatched&&workspaceWriteUncertain(error)
        setStatus(uncertain?copy('The outcome is uncertain. Your draft is kept; review the current state before another change.'):copy('The operation was refused. Nothing was retried.'),uncertain?'uncertain':'failed')
        return false
      }finally{busy=false;sync()}
    }
    const restoreItem=async(item:{id:string;originalPath:string;name:string;sizeBytes:number;deletedAt:string})=>{
      const confirmed=await askDialog?.({title:copy('Restore from trash'),body:item.originalPath,confirm:copy('Restore file')})
      if(confirmed!==true)return
      await run(async()=>({op:'restore',trashId:item.id,overwrite:false}),async(request,reply)=>{
        const entry=workspaceEntry(reply)
        const ceiling=entry.kind==='directory'?0o750:0o640
        if(entry.kind==='symlink'||entry.mode<=0||(entry.mode&~ceiling)!==0)throw new Error('invalid_restore_ack')
        const remaining=workspaceTrashList(await request({op:'list-trash'})) as {id:string}[]
        if(remaining.some(value=>value.id===item.id))throw new Error('restore_not_observed')
      },async request=>{workspaceTrashList(await request({op:'list-trash'}))})
    }
    const purgeItem=async(item:{id:string;originalPath:string;name:string;sizeBytes:number;deletedAt:string})=>{
      const confirmed=await askDialog?.({title:copy('Delete for good'),body:item.originalPath+' — '+copy('This item will be deleted permanently and cannot be restored.'),confirm:copy('Delete for good'),danger:true})
      if(confirmed!==true)return
      // originalPath and deletedAt pin the reviewed revision; a changed or missing item is refused unchanged.
      await run(async()=>({op:'purge-trash',trashId:item.id,originalPath:item.originalPath,deletedAt:item.deletedAt}),async(request,reply)=>{
        const removed=workspaceTrash(reply,item.originalPath)
        if(removed.id!==item.id||removed.deletedAt!==item.deletedAt)throw new Error('invalid_purge_ack')
        if((workspaceTrashList(await request({op:'list-trash'})) as {id:string}[]).some(value=>value.id===item.id))throw new Error('purge_not_observed')
      },async request=>{workspaceTrashList(await request({op:'list-trash'}))})
    }
    root.querySelector<HTMLButtonElement>('[data-action="refresh-files"]')?.addEventListener('click',()=>{if(eligible()&&!busy)void load()})
    root.querySelector<HTMLButtonElement>('[data-action="empty-trash"]')?.addEventListener('click',event=>{
      event.stopPropagation()
      if(!eligible()||busy||uncertain)return
      void (async()=>{
        const confirmed=await askDialog?.({title:copy('Empty trash'),body:copy('Trash items will be deleted permanently.'),confirm:copy('Delete permanently'),danger:true})
        if(confirmed!==true)return
        await run(async()=>({op:'empty-trash'}),async(request,reply)=>{
          if(!workspaceObject(reply)||typeof reply.removed!=='number'||!Number.isSafeInteger(reply.removed)||reply.removed<0||reply.removed>10000)throw new Error('invalid_empty_trash_ack')
          if((workspaceTrashList(await request({op:'list-trash'})) as {id:string}[]).length)throw new Error('trash_not_empty')
        },async request=>{workspaceTrashList(await request({op:'list-trash'}))})
      })()
    })
    sync();void load()
  })
}

export const FILE_WORKSPACE_CLIENT_BINDING = `(function(askDialog) { const formatClientBytes=${ASCII_BYTES_BINDING};const formatDisplayDateTime=${DISPLAY_DATETIME_BINDING};const WORKSPACE_EDIT_BYTES=${WORKSPACE_EDIT_BYTES};const WORKSPACE_BINARY_BYTES=${WORKSPACE_BINARY_BYTES};${clientTemplate.toString()};${clientTemplateSlot.toString()};${cloneClientTemplate.toString()};${createFilePresentation.toString()};${fileWorkspaceTemplates.toString()};${workspaceObject.toString()};${workspacePath.toString()};${workspaceLeaf.toString()};${workspaceMode.toString()};${workspaceTextBytes.toString()};${workspaceTime.toString()};${workspaceEntry.toString()};${workspaceListing.toString()};${workspaceText.toString()};${workspaceBinary.toString()};${workspaceCharsetLimit.toString()};${workspaceDecoded.toString()};${workspaceWriteUncertain.toString()};${createFileWorkspace.toString()};${workspaceTrash.toString()};${workspaceTrashList.toString()};${workspaceRelocateRefusal.toString()};${workspaceArchiveRefusal.toString()};(${bindFileWorkspace.toString()})(askDialog);(${bindTrashWorkspace.toString()})(askDialog); })`
