import { t, formatNumber } from './i18n';
import { useEffect, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import { sendPoll, toApiError } from './api';
import type { ApiError, ConversationMessage } from './api';
import { ErrorNotice } from './AuthPanel';

const MAX_OPTIONS = 12;

export function PollDialog({ accountId, chatId, chatTitle, onSent, onClose }: {
  accountId: string;
  chatId: string;
  chatTitle: string;
  onSent: (message: ConversationMessage) => void;
  onClose: () => void;
}) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const questionRef = useRef<HTMLInputElement>(null);
  const opener = useRef<HTMLElement | null>(null);
  const [question, setQuestion] = useState('');
  const [options, setOptions] = useState(['', '']);
  const [anonymous, setAnonymous] = useState(true);
  const [multiple, setMultiple] = useState(false);
  const [quiz, setQuiz] = useState(false);
  const [correct, setCorrect] = useState<number | null>(null);
  const [explanation, setExplanation] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);

  if (opener.current === null && typeof document !== 'undefined' && document.activeElement instanceof HTMLElement) {
    opener.current = document.activeElement;
  }

  useEffect(() => {
    dialogRef.current?.showModal();
    questionRef.current?.focus();
    return () => {
      dialogRef.current?.close();
      opener.current?.focus();
    };
  }, []);

  function updateOption(index: number, value: string) {
    setOptions((current) => current.map((option, position) => position === index ? value : option));
    setError(null);
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    const kept = options.map((option, index) => ({ text: option.trim(), index })).filter((option) => option.text);
    const trimmed = kept.map((option) => option.text);
    if (!question.trim()) {
      setError({ code: 'invalid_poll', message: t("Enter a poll question.") });
      return;
    }
    if (trimmed.length < 2) {
      setError({ code: 'invalid_poll', message: t("Add at least two non-empty answer options.") });
      return;
    }
    const correctPosition = quiz && correct !== null ? kept.findIndex((option) => option.index === correct) : -1;
    if (quiz && correctPosition < 0) {
      setError({ code: 'invalid_poll', message: t("Choose a non-empty correct quiz answer.") });
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const message = await sendPoll(accountId, chatId, question, trimmed, anonymous, quiz ? false : multiple, quiz ? [correctPosition] : null, quiz && explanation.trim() ? explanation.trim() : null);
      onSent(message);
      onClose();
    } catch (cause) {
      setError(toApiError(cause));
    } finally {
      setBusy(false);
    }
  }

  return (
    <dialog ref={dialogRef} className="forward-dialog poll-dialog" aria-labelledby="poll-heading" aria-describedby="poll-description"
      onCancel={(event) => { if (busy) event.preventDefault(); else onClose(); }}>
      <form onSubmit={(event) => void submit(event)} aria-busy={busy}>
        <h3 id="poll-heading">{t("Create a poll")}</h3>
        <p id="poll-description">{t("Send a poll to {title}. Polls are sent immediately and are not part of the message queue.", { title: chatTitle })}</p>
        <label htmlFor="poll-question">{t("Question")}</label>
        <input ref={questionRef} id="poll-question" dir="auto" value={question} maxLength={300} disabled={busy} required
          onChange={(event) => { setQuestion(event.target.value); setError(null); }} />
        <fieldset className="poll-options-editor">
          <legend>{t("Answer options")}</legend>
          {options.map((option, index) => (
            <div className="poll-option-editor" key={index}>
              <label htmlFor={`poll-option-${index}`}>{t("Option {number}", { number: formatNumber(index + 1) })}</label>
              <input id={`poll-option-${index}`} dir="auto" value={option} maxLength={100} disabled={busy}
                onChange={(event) => updateOption(index, event.target.value)} />
              {quiz && <label className="check-label poll-correct-choice">
                <input type="radio" name="poll-correct" checked={correct === index} disabled={busy} aria-label={t("Correct answer {number}", { number: formatNumber(index + 1) })}
                  onChange={() => { setCorrect(index); setError(null); }} />
                {t("Correct")}
              </label>}
              {options.length > 2 && <button type="button" className="secondary-button" disabled={busy} aria-label={t("Remove option {number}", { number: formatNumber(index + 1) })}
                onClick={() => {
                  setOptions((current) => current.filter((_, position) => position !== index));
                  setCorrect((current) => current === null ? null : current === index ? null : current > index ? current - 1 : current);
                }}>{t("Remove")}</button>}
            </div>
          ))}
          {options.length < MAX_OPTIONS && <button type="button" className="secondary-button" disabled={busy}
            onClick={() => setOptions((current) => [...current, ''])}>{t("Add option")}</button>}
        </fieldset>
        <div className="composer-options">
          <label className="check-label"><input type="checkbox" checked={anonymous} disabled={busy} onChange={(event) => setAnonymous(event.target.checked)} />{t("Anonymous voters")}</label>
          <label className="check-label"><input type="checkbox" checked={multiple} disabled={busy || quiz} onChange={(event) => setMultiple(event.target.checked)} />{t("Allow multiple answers")}</label>
          <label className="check-label"><input type="checkbox" checked={quiz} disabled={busy} onChange={(event) => { setQuiz(event.target.checked); if (event.target.checked) setMultiple(false); setError(null); }} />{t("Quiz mode")}</label>
        </div>
        {quiz && <>
          <label htmlFor="poll-explanation">{t("Explanation (optional)")}</label>
          <textarea id="poll-explanation" dir="auto" value={explanation} maxLength={200} disabled={busy}
            onChange={(event) => { setExplanation(event.target.value); setError(null); }} />
          <p className="field-hint">{t("Quizzes have one correct answer. Voters see the explanation after answering.")}</p>
        </>}
        {error && <ErrorNotice error={error} />}
        <div className="forward-actions">
          <button type="button" className="secondary-button" disabled={busy} onClick={onClose}>{t("Cancel")}</button>
          <button type="submit" className="primary-button" disabled={busy || !question.trim() || options.filter((option) => option.trim()).length < 2}>{busy ? t("Sending poll…") : t("Send poll")}</button>
        </div>
      </form>
    </dialog>
  );
}
