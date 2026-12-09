import { safeExternalUrl } from './urlSafety';
import { t } from './i18n';
import { useState } from 'react';
import type { ReactNode } from 'react';
import type { TextEntity } from './api';

interface Props {
  text: string;
  entities?: readonly TextEntity[];
}

type RangeNode = { entity: TextEntity; id: number; start: number; end: number; children: (RangeNode | string)[] };
const supportedKinds: Record<string, true | undefined> = {
  bold: true, italic: true, underline: true, strikethrough: true, spoiler: true,
  code: true, pre: true, blockquote: true, expandable_blockquote: true, text_link: true,
};

// JavaScript string indices, like Telegram entity offsets, count UTF-16 units.
function isBoundary(text: string, offset: number): boolean {
  return !(offset > 0 && offset < text.length
    && text.charCodeAt(offset - 1) >= 0xd800 && text.charCodeAt(offset - 1) <= 0xdbff
    && text.charCodeAt(offset) >= 0xdc00 && text.charCodeAt(offset) <= 0xdfff);
}

function FormattedContent({ text, entities = [] }: Props) {
  const [revealed, setRevealed] = useState<ReadonlySet<number>>(() => new Set());
  const [expanded, setExpanded] = useState<ReadonlySet<number>>(() => new Set());
  const plain = <div className="message-text formatted-text" dir="auto">{text}</div>;
  if (!entities.length) return plain;
  if (entities.some(({ offset, length }) => !Number.isInteger(offset) || !Number.isInteger(length)
    || offset < 0 || length <= 0 || offset > text.length || length > text.length - offset
    || !isBoundary(text, offset) || !isBoundary(text, offset + length))) return plain;

  const ranges = entities.map((entity, id) => ({ entity, id }))
    .filter(({ entity }) => Object.hasOwn(supportedKinds, entity.kind))
    .sort((a, b) => a.entity.offset - b.entity.offset || b.entity.length - a.entity.length || a.id - b.id);
  const boundaries = [...new Set([0, text.length, ...ranges.flatMap(({ entity }) => [entity.offset, entity.offset + entity.length])])].sort((a, b) => a - b);
  const roots: (RangeNode | string)[] = [];
  let stack: RangeNode[] = [];
  // Reopen crossing ranges at their intersection; every character is emitted once.
  for (let i = 0; i < boundaries.length - 1; i += 1) {
    const start = boundaries[i];
    const end = boundaries[i + 1];
    const active = ranges.filter(({ entity }) => entity.offset <= start && entity.offset + entity.length >= end);
    let common = 0;
    while (common < stack.length && common < active.length && stack[common].id === active[common].id) common += 1;
    stack.length = common;
    for (let j = common; j < active.length; j += 1) {
      const node: RangeNode = { ...active[j], start, end, children: [] };
      (stack.length ? stack[stack.length - 1].children : roots).push(node);
      stack.push(node);
    }
    (stack.length ? stack[stack.length - 1].children : roots).push(text.slice(start, end));
    for (const node of stack) node.end = end;
  }

  function render(nodes: (RangeNode | string)[], insideLink = false): ReactNode {
    return nodes.map((node, index) => {
      if (typeof node === 'string') return node;
      const { entity, id } = node;
      const key = `${id}:${index}`;
      const href = entity.kind === 'text_link' && !insideLink ? safeExternalUrl(entity.url) : undefined;
      const children = entity.kind === 'spoiler' && !revealed.has(id) ? null : render(node.children, insideLink || Boolean(href));
      switch (entity.kind) {
        case 'bold': return <strong key={key}>{children}</strong>;
        case 'italic': return <em key={key}>{children}</em>;
        case 'underline': return <u key={key}>{children}</u>;
        case 'strikethrough': return <s key={key}>{children}</s>;
        case 'code': return <code key={key}>{children}</code>;
        case 'pre': return <span className="formatted-pre" data-language={entity.language || undefined} key={key}><code>{children}</code></span>;
        case 'blockquote': return <span className="formatted-quote" key={key}>{children}</span>;
        case 'expandable_blockquote': return <span className="formatted-quote" key={key}>
          <button type="button" className="formatted-quote-toggle" aria-expanded={expanded.has(id)} onClick={(event) => {
            event.stopPropagation();
            setExpanded((previous) => { const next = new Set(previous); if (next.has(id)) next.delete(id); else next.add(id); return next; });
          }}>{expanded.has(id) ? t("Collapse quote") : t("Show quote")}</button>
          <span className="formatted-quote-content" hidden={!expanded.has(id)}>{children}</span>
        </span>;
        case 'spoiler': return revealed.has(id) ? <span key={key} className="formatted-spoiler revealed">{children}</span>
          : <button type="button" key={key} className="formatted-spoiler" aria-label={t("Reveal spoiler")} onClick={(event) => {
            event.preventDefault(); event.stopPropagation(); setRevealed((previous) => new Set(previous).add(id));
          }} onKeyDown={(event) => {
            if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); event.stopPropagation(); setRevealed((previous) => new Set(previous).add(id)); }
          }}><span aria-hidden="true">{text.slice(node.start, node.end)}</span></button>;
        case 'text_link': return href ? <a key={key} href={href} target="_blank" rel="noopener noreferrer" onClick={(event) => event.stopPropagation()}>{children}</a> : <span key={key}>{children}</span>;
        default: return <span key={key}>{children}</span>;
      }
    });
  }
  return <div className="message-text formatted-text" dir="auto">{render(roots)}</div>;
}

export function FormattedText(props: Props) {
  return <FormattedContent key={props.text} {...props} />;
}
