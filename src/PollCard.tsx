import { t, plural, formatNumber } from './i18n';
import { useEffect, useState } from 'react';
import { addPollOption, stopPoll, toApiError, votePoll } from './api';
import type { ApiError, ConversationMessage, PollView } from './api';
import { ErrorNotice } from './AuthPanel';

export function PollCard({ accountId, chatId, message }: { accountId: string; chatId: string; message: ConversationMessage }) {
  const source = message.poll;
  const [localPoll, setLocalPoll] = useState<PollView | null>(null);
  const [selected, setSelected] = useState<number[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);
  const [addingOption, setAddingOption] = useState(false);
  const [optionText, setOptionText] = useState('');
  const [managing, setManaging] = useState(false);
  const [confirmStop, setConfirmStop] = useState(false);

  useEffect(() => {
    setLocalPoll(null);
    setSelected([]);
    setError(null);
  }, [message.poll?.id, message.poll?.totalVoters]);

  if (!source) return null;
  const poll = localPoll ?? source;
  const total = poll.options.reduce((sum, option) => sum + option.votes, 0);
  const toggle = (index: number) => {
    if (poll.closed || busy) return;
    setSelected((current) => {
      if (poll.multiple) return current.includes(index) ? current.filter((value) => value !== index) : [...current, index];
      return current.includes(index) ? [] : [index];
    });
    setError(null);
  };
  async function submit() {
    if (selected.length === 0 || busy || poll.closed) return;
    setBusy(true);
    setError(null);
    try {
      const result = await votePoll(accountId, chatId, message.id, [...selected].sort((a, b) => a - b));
      setLocalPoll(result);
      setSelected([]);
    } catch (cause) {
      setError(toApiError(cause));
    } finally {
      setBusy(false);
    }
  }

  async function addOption() {
    const text = optionText.trim();
    if (!text || managing) return;
    setManaging(true);
    setError(null);
    try {
      setLocalPoll(await addPollOption(accountId, chatId, message.id, text));
      setOptionText('');
      setAddingOption(false);
    } catch (cause) {
      setError(toApiError(cause));
    } finally {
      setManaging(false);
    }
  }

  async function closePoll() {
    if (managing) return;
    setManaging(true);
    setError(null);
    try {
      setLocalPoll(await stopPoll(accountId, chatId, message.id));
      setConfirmStop(false);
    } catch (cause) {
      setError(toApiError(cause));
    } finally {
      setManaging(false);
    }
  }

  return (
    <section className="poll-card" aria-label={t("Poll: {question}", { question: poll.question })}>
      <div className="poll-heading">
        <h4 dir="auto">{poll.question}</h4>
        <p className="field-hint">{poll.anonymous ? t("Anonymous poll") : t("Public voters")}{poll.multiple ? t(" · Multiple answers") : ''}{poll.closed ? t(" · Closed") : ''}</p>
      </div>
      <ul className="poll-options">
        {poll.options.map((option, index) => {
          const percent = total === 0 ? 0 : Math.round((option.votes / total) * 100);
          return (
            <li key={`${index}:${option.text}`}>
              <label className={`poll-option${option.correct ? ' correct' : ''}`}>
                <input type={poll.multiple ? 'checkbox' : 'radio'} name={`poll-${message.id}`} checked={selected.includes(index)}
                  disabled={poll.closed || busy} onChange={() => toggle(index)} />
                <span className="poll-option-text" dir="auto">{option.text}</span>
                <span className="poll-option-meta">{formatNumber(option.votes)} · {formatNumber(percent / 100, { style: 'percent' })}</span>
                <span className="poll-bar" aria-hidden="true"><span style={{ width: `${percent}%` }} /></span>
              </label>
            </li>
          );
        })}
      </ul>
      <div className="poll-footer">
        <p className="field-hint">{plural("{count} voter", "{count} voters", poll.totalVoters)}{poll.quiz ? t(" · Quiz") : ''}</p>
        {!poll.closed && <button className="secondary-button" type="button" disabled={busy || selected.length === 0} onClick={() => void submit()}>{busy ? t("Voting…") : t("Vote")}</button>}
      </div>
      {poll.explanation && <p className="poll-explanation" dir="auto">{poll.explanation}</p>}
      {message.outgoing && !poll.closed && <div className="poll-management">
        {!poll.quiz && (addingOption
          ? <form className="poll-add-option" onSubmit={(event) => { event.preventDefault(); void addOption(); }}>
            <label htmlFor={`poll-new-option-${message.id}`}>{t("New option")}</label>
            <input id={`poll-new-option-${message.id}`} dir="auto" value={optionText} maxLength={100} disabled={managing} onChange={(event) => { setOptionText(event.target.value); setError(null); }} />
            <button className="secondary-button" type="submit" disabled={managing || !optionText.trim()}>{managing ? t("Adding…") : t("Add option")}</button>
            <button className="secondary-button" type="button" disabled={managing} onClick={() => { setAddingOption(false); setOptionText(''); }}>{t("Cancel")}</button>
          </form>
          : <button className="secondary-button" type="button" disabled={managing} onClick={() => setAddingOption(true)}>{t("Add option")}</button>)}
        {confirmStop
          ? <div className="poll-stop-confirm"><p>{t("Stop this poll? Voting will close permanently.")}</p>
            <button className="destructive-button" type="button" disabled={managing} onClick={() => void closePoll()}>{managing ? t("Stopping…") : t("Stop poll")}</button>
            <button className="secondary-button" type="button" disabled={managing} onClick={() => setConfirmStop(false)}>{t("Cancel")}</button></div>
          : <button className="secondary-button" type="button" disabled={managing} onClick={() => setConfirmStop(true)}>{t("Stop poll")}</button>}
      </div>}
      {error && <ErrorNotice error={error} />}
    </section>
  );
}
