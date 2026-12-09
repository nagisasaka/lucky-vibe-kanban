import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { MarkdownPreview } from '../../packages/web-core/src/shared/components/MarkdownPreview';
import { ChatCode } from '../../packages/ui/src/components/ChatCode';
import { ChatAggregatedToolEntries } from '../../packages/ui/src/components/ChatAggregatedToolEntries';

const api = window as any;
function Harness() {
  const [expanded, setExpanded] = useState(false);
  const [code, setCode] = useState('');
  const [language, setLanguage] = useState<string | undefined>('bash');
  const [markdown, setMarkdown] = useState(
    '```json\n{"initial": true}\n```\n\n```unknown-language\n  untouched  \n```'
  );
  api.setCode = setCode;
  api.setLanguage = setLanguage;
  api.setMarkdown = setMarkdown;
  return (
    <>
      <input id="composer" />
      <pre id="code">
        <ChatCode code={code} language={language} />
      </pre>
      <ChatAggregatedToolEntries
        summary="command"
        entries={[
          {
            expansionKey: 'command',
            summary: 'command',
            command: code,
            content: 'plain output',
          },
        ]}
        expanded={expanded}
        isHovered={false}
        onToggle={() => setExpanded((value) => !value)}
        onHoverChange={() => {}}
      />
      <div id="markdown">
        <MarkdownPreview content={markdown} scoped theme="light" />
      </div>
    </>
  );
}
createRoot(document.getElementById('root')!).render(<Harness />);
