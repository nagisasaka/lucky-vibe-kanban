import React, {useRef,useState} from 'react';
import {createRoot} from 'react-dom/client';
import {LexicalComposer} from '@lexical/react/LexicalComposer';
import {PlainTextPlugin} from '@lexical/react/LexicalPlainTextPlugin';
import {ContentEditable} from '@lexical/react/LexicalContentEditable';
import {LexicalErrorBoundary} from '@lexical/react/LexicalErrorBoundary';
import {useLexicalComposerContext} from '@lexical/react/LexicalComposerContext';
import {$getSelection,$isRangeSelection,KEY_ENTER_COMMAND} from 'lexical';
import {HistoryPlugin} from '@lexical/react/LexicalHistoryPlugin';
import {MarkdownSyncPlugin} from '../../packages/ui/src/components/MarkdownSyncPlugin';
import {PlainTextPastePlugin} from '../../packages/ui/src/components/PlainTextPastePlugin';
import {KeyboardCommandsPlugin} from '../../packages/ui/src/components/KeyboardCommandsPlugin';
import {TypeaheadOpenProvider} from '../../packages/ui/src/components/TypeaheadOpenContext';
import {createDecoratorNode} from '../../packages/ui/src/components/create-decorator-node';
import { $setPlainText } from '../../packages/ui/src/lib/plainTextEditor';
import { isMarkdownAttachment } from '../../packages/ui/src/lib/markdownAttachments';
const attachment = createDecoratorNode<{label:string;src:string}>({
 type:'fixture-attachment',
 source: d => `[${d.label}](${d.src})`,
 component: ({data,onRemove}) => <button onClick={onRemove}>Remove {data.label}</button>,
});
const $load = (value: string) => $setPlainText(value, (src, label, image) =>
 !image && isMarkdownAttachment(src) ? attachment.createNode({src,label}) : undefined);
const api=window as any;
api.sent=[];api.files=[];
function Capture(){
 const [editor]=useLexicalComposerContext();api.editor=editor;
 api.enter=(composing=false)=>editor.dispatchCommand(KEY_ENTER_COMMAND,new KeyboardEvent('keydown',{key:'Enter',isComposing:composing,cancelable:true}));
 api.oldFormat=()=>editor.update(()=>{const s=$getSelection();if($isRangeSelection(s))s.setFormat('code')});
 return null;
}
function App(){
 const submitValueRef = useRef<(() => boolean) | undefined>();
 const [value,setValue]=useState('');api.value=value;api.restore=setValue;
 return <LexicalComposer initialConfig={{namespace:'literal-chat',nodes:[attachment.Node],onError:e=>{throw e}}}>
  <Capture/><HistoryPlugin/>
  <MarkdownSyncPlugin plainText value={value} onChange={setValue} $load={$load} submitValueRef={submitValueRef} editable />
  <PlainTextPlugin contentEditable={<ContentEditable style={{whiteSpace:'pre-wrap'}} aria-label="Chat input" onPasteCapture={e=>{if(e.clipboardData.files.length){e.preventDefault();e.stopPropagation();api.files.push(...Array.from(e.clipboardData.files).map(f=>f.name))}}}/>} placeholder={null} ErrorBoundary={LexicalErrorBoundary}/>
  <PlainTextPastePlugin/>
  <TypeaheadOpenProvider><KeyboardCommandsPlugin submitValueRef={submitValueRef} sendShortcut="Enter" onCmdEnter={()=>{api.sent.push(value);setValue('')}}/></TypeaheadOpenProvider>
 </LexicalComposer>
}
createRoot(document.getElementById('root')!).render(<App/>);
