import { t, plural, formatDateTime } from './i18n';
import { useEffect, useRef, useState } from 'react';
import type { FormEvent, ReactNode } from 'react';
import { getWelcomeMessages, toApiError } from './api';
import type { ApiError, ConversationChat, WelcomeMessage } from './api';
import { MediaAssetView } from './MessageMedia';
import * as social from './socialApi';
import type {
  ManagedChat,
  ManagedInviteLink,
  ManagedJoinRequest,
  ManagedMember,
  ManagedProfile,
  ManagedTopic,
  InviteQr,
} from './socialApi';
import './community.css';

type ErrorState = ApiError | null;

type ConfirmRequest = {
  title: string;
  body: string;
  action: () => Promise<void>;
};

function errorFor(cause: unknown): ApiError {
  return toApiError(cause);
}

function userLabel(user: { displayName: string; username: string | null; id: string }): string {
  return user.username ? `${user.displayName} (@${user.username})` : `${user.displayName} · ${user.id}`;
}

function dateLabel(seconds: number | null | undefined): string {
  if (!seconds) return t('Unknown date');
  return formatDateTime(new Date(seconds * 1000));
}

function idLines(value: string): string[] {
  return Array.from(new Set(value.split(/[\s,]+/).map((item) => item.trim()).filter(Boolean)));
}

function splitName(value: string): { firstName: string; lastName: string } {
  const pieces = value.trim().split(/\s+/).filter(Boolean);
  return { firstName: pieces.shift() ?? '', lastName: pieces.join(' ') };
}

function PanelFrame({ title, onClose, children }: { title: string; onClose: () => void; children: ReactNode }) {
  const panel = useRef<HTMLElement>(null);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  useEffect(() => {
    const opener = document.activeElement;
    panel.current?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        if (document.querySelector('.community-confirm[open]')) return;
        closeRef.current();
      }
      if (document.querySelector('.community-confirm[open]')) return;
      if (event.key !== 'Tab' || !panel.current) return;
      const focusable = panel.current.querySelectorAll<HTMLElement>('button:not(:disabled), input:not(:disabled), textarea:not(:disabled), select:not(:disabled), [tabindex]:not([tabindex="-1"])');
      if (!focusable.length) { event.preventDefault(); panel.current.focus(); return; }
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      if (event.shiftKey && (document.activeElement === first || document.activeElement === panel.current)) { event.preventDefault(); last.focus(); }
      else if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first.focus(); }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      if (opener instanceof HTMLElement && opener.isConnected) opener.focus();
    };
  }, []);
  return (
    <div className="community-backdrop" onMouseDown={(event) => { if (event.target === event.currentTarget) onClose(); }}>
      <section ref={panel} className="community-panel" role="dialog" aria-modal="true" aria-label={title} tabIndex={-1}>
        <header className="community-panel-header">
          <h2>{title}</h2>
          <button type="button" className="secondary-button" onClick={onClose} aria-label={t('Close {title}', { title })}>{t("Close")}</button>
        </header>
        {children}
      </section>
    </div>
  );
}
function ErrorNotice({ error }: { error: ErrorState }) {
  return error ? <div className="community-error" role="alert">{t(error.message)}</div> : null;
}

function Notice({ children }: { children: ReactNode }) {
  return <p className="community-notice" role="status">{children}</p>;
}

function ConfirmDialog({ request, busy, onCancel, onConfirm }: {
  request: ConfirmRequest;
  busy: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const cancel = useRef<HTMLButtonElement>(null);
  const opener = useRef<Element | null>(null);
  useEffect(() => {
    const element = dialog.current;
    opener.current = document.activeElement;
    if (!element) return;
    if (!element.open) element.showModal();
    cancel.current?.focus();
    return () => {
      if (element.open) element.close();
      if (opener.current instanceof HTMLElement && opener.current.isConnected) opener.current.focus();
    };
  }, []);
  return (
    <dialog ref={dialog} className="community-confirm" aria-label={request.title} onCancel={(event) => { event.preventDefault(); if (!busy) onCancel(); }}>
      <h2>{request.title}</h2>
      <p>{request.body}</p>
      <div className="community-actions">
        <button ref={cancel} type="button" className="secondary-button" disabled={busy} onClick={onCancel}>{t("Cancel")}</button>
        <button type="button" className="danger-button" disabled={busy} onClick={onConfirm}>{busy ? t('Working…') : t('Confirm')}</button>
      </div>
    </dialog>
  );
}

function initials(displayName: string): string {
  return displayName.trim().split(/\s+/).slice(0, 2).map((part) => part[0]?.toUpperCase() ?? '').join('') || '?';
}

function MemberRow({ member, canManage, busy, onRemove }: {
  member: ManagedMember;
  canManage: boolean;
  busy: boolean;
  onRemove: (member: ManagedMember) => void;
}) {
  return (
    <li className="community-list-row">
      <span className="community-avatar" aria-hidden="true">{initials(member.user.displayName)}</span>
      <div className="community-row-main">
        <strong><bdi>{member.user.displayName}</bdi></strong>
        <span><bdi>{member.user.username ? `@${member.user.username}` : member.user.id}</bdi> · {t(({ owner: 'Owner', administrator: 'Administrator', member: 'Member', restricted: 'Restricted', left: 'Left', banned: 'Banned' })[member.status])}</span>
        {member.customTitle ? <small><bdi>{member.customTitle}</bdi></small> : null}
      </div>
      {canManage && member.status !== 'owner' && member.canBeEdited ? (
        <button type="button" className="danger-link" disabled={busy} onClick={() => onRemove(member)}>{t("Remove")}</button>
      ) : null}
    </li>
  );
}

function ChatInfoPanelContent({ accountId, chat, onClose, onChanged }: {
  accountId: string;
  chat: ConversationChat;
  onClose: () => void;
  onChanged: (chat: ManagedChat) => void;
}) {
  type Tab = 'overview' | 'members' | 'invites' | 'topics' | 'requests';
  const [tab, setTab] = useState<Tab>('overview');
  const [details, setDetails] = useState<ManagedChat | null>(null);
  const [loadingDetails, setLoadingDetails] = useState(true);
  const [error, setError] = useState<ErrorState>(null);
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState('');
  const [confirm, setConfirm] = useState<ConfirmRequest | null>(null);
  const [confirmBusy, setConfirmBusy] = useState(false);
  const requestRef = useRef(0);

  const [title, setTitle] = useState('');
  const [description, setDescription] = useState('');
  const [username, setUsername] = useState('');
  const [slowMode, setSlowMode] = useState('0');

  const [memberQuery, setMemberQuery] = useState('');
  const [memberFilter, setMemberFilter] = useState('all');
  const [memberOffset, setMemberOffset] = useState(0);
  const [members, setMembers] = useState<ManagedMember[]>([]);
  const [memberHasMore, setMemberHasMore] = useState(false);
  const [membersLoading, setMembersLoading] = useState(false);
  const [memberFailures, setMemberFailures] = useState<string[]>([]);
  const [memberReload, setMemberReload] = useState(0);
  const [addMemberIds, setAddMemberIds] = useState('');

  const [invites, setInvites] = useState<ManagedInviteLink[]>([]);
  const [primaryInvite, setPrimaryInvite] = useState<string | null>(null);
  const [inviteName, setInviteName] = useState('');
  const [inviteLimit, setInviteLimit] = useState('');
  const [inviteDays, setInviteDays] = useState('');
  const [inviteApproval, setInviteApproval] = useState(false);
  const [inviteQr, setInviteQr] = useState<InviteQr | null>(null);
  const [qrBusy, setQrBusy] = useState(false);

  const [topics, setTopics] = useState<ManagedTopic[]>([]);
  const [topicQuery, setTopicQuery] = useState('');
  const [newTopic, setNewTopic] = useState('');
  const [editingTopic, setEditingTopic] = useState<number | null>(null);
  const [editingTitle, setEditingTitle] = useState('');

  const [requests, setRequests] = useState<ManagedJoinRequest[]>([]);
  const [requestQuery, setRequestQuery] = useState('');
  const [welcomeMessages, setWelcomeMessages] = useState<WelcomeMessage[] | null>(null);
  const [welcomeLoading, setWelcomeLoading] = useState(false);

  useEffect(() => {
    const token = ++requestRef.current;
    setDetails(null);
    setLoadingDetails(true);
    setError(null);
    setNotice('');
    setTab('overview');
    setMembers([]);
    setInvites([]);
    setTopics([]);
    setRequests([]);
    void social.getChatDetails(accountId, chat.id).then((result) => {
      if (requestRef.current !== token) return;
      setDetails(result);
      setTitle(result.title);
      setDescription(result.description ?? '');
      setUsername(result.username ?? '');
      setSlowMode(String(result.slowModeSeconds));
    }).catch((cause: unknown) => {
      if (requestRef.current === token) setError(errorFor(cause));
    }).finally(() => {
      if (requestRef.current === token) setLoadingDetails(false);
    });
  }, [accountId, chat.id]);

  async function refreshDetails(): Promise<ManagedChat | null> {
    try {
      const result = await social.getChatDetails(accountId, chat.id);
      setDetails(result);
      setTitle(result.title);
      setDescription(result.description ?? '');
      setUsername(result.username ?? '');
      setSlowMode(String(result.slowModeSeconds));
      onChanged(result);
      return result;
    } catch (cause) {
      setError(errorFor(cause));
      return null;
    }
  }

  async function loadWelcomeMessages() {
    if (welcomeLoading) return;
    setWelcomeLoading(true);
    setError(null);
    try {
      setWelcomeMessages(await getWelcomeMessages(accountId, chat.id));
    } catch (cause) {
      setError(errorFor(cause));
    } finally {
      setWelcomeLoading(false);
    }
  }

  async function run(actionName: string, action: () => Promise<void>, after?: () => Promise<void>) {
    if (busy) return;
    setBusy(actionName);
    setError(null);
    setNotice('');
    try {
      await action();
      if (after) await after();
    } catch (cause) {
      setError(errorFor(cause));
    } finally {
      setBusy('');
    }
  }

  function ask(request: ConfirmRequest) {
    if (busy || confirmBusy) return;
    setConfirm(request);
  }

  async function confirmAction() {
    if (!confirm || confirmBusy) return;
    setConfirmBusy(true);
    setError(null);
    try {
      await confirm.action();
      setConfirm(null);
    } catch (cause) {
      setError(errorFor(cause));
      setConfirm(null);
    } finally {
      setConfirmBusy(false);
    }
  }

  const privileges = details?.myPrivileges;
  const canChangeInfo = Boolean(details && (details.isCreator || privileges?.changeInfo === true));
  const canManageMembers = Boolean(details && (details.isCreator || privileges?.manageChat === true || privileges?.restrictMembers === true));
  const canInvite = Boolean(details && (details.isCreator || privileges?.inviteUsers === true));
  const canTopics = Boolean(details && details.isForum && (details.isCreator || privileges?.manageTopics === true));
  const canReviewRequests = Boolean(details && (details.isCreator || privileges?.manageChat === true || privileges?.inviteUsers === true));

  async function saveOverview(event: FormEvent) {
    event.preventDefault();
    if (!canChangeInfo) return;
    await run('save-overview', async () => {
      if (title.trim() !== (details?.title ?? '')) await social.setChatTitle(accountId, chat.id, title.trim());
      if (description.trim() !== (details?.description ?? '')) await social.setChatDescription(accountId, chat.id, description.trim());
      const nextUsername = username.trim().replace(/^@/, '') || null;
      if (nextUsername !== (details?.username ?? null)) await social.setChatUsername(accountId, chat.id, nextUsername);
      const nextSlowMode = Math.max(0, Math.min(86400, Number.parseInt(slowMode, 10) || 0));
      if (nextSlowMode !== (details?.slowModeSeconds ?? 0)) await social.setChatSlowMode(accountId, chat.id, nextSlowMode);
    }, async () => { await refreshDetails(); setNotice(t('Chat settings saved.')); });
  }

  useEffect(() => {
    if (tab !== 'members' || !details) return;
    const token = ++requestRef.current;
    setMembersLoading(true);
    void (async () => {
      try {
        if (memberFilter === 'admins') {
          const result = await social.listAdministrators(accountId, chat.id);
          const filtered = memberQuery.trim().toLowerCase();
          const values = filtered ? result.filter((member) => userLabel(member.user).toLowerCase().includes(filtered)) : result;
          if (requestRef.current !== token) return;
          setMembers(memberOffset === 0 ? values : []);
          setMemberHasMore(false);
        } else {
          const result = await social.listMembers(accountId, chat.id, memberQuery, memberFilter, memberOffset, 50);
          if (requestRef.current !== token) return;
          setMembers((current) => memberOffset === 0 ? result.items : [...current, ...result.items]);
          setMemberHasMore(result.hasMore);
        }
      } catch (cause) {
        if (requestRef.current === token) setError(errorFor(cause));
      } finally {
        if (requestRef.current === token) setMembersLoading(false);
      }
    })();
  }, [accountId, chat.id, tab, details, memberFilter, memberQuery, memberOffset, memberReload]);

  useEffect(() => {
    if (tab !== 'invites' || !details) return;
    const token = ++requestRef.current;
    setBusy('load-invites');
    void Promise.allSettled([social.listInviteLinks(accountId, chat.id), social.getPrimaryInviteLink(accountId, chat.id)]).then((results) => {
      if (requestRef.current !== token) return;
      const [links, primary] = results;
      if (links.status === 'fulfilled') setInvites(links.value);
      if (primary.status === 'fulfilled') setPrimaryInvite(primary.value);
      const failed = results.find((result) => result.status === 'rejected');
      if (failed?.status === 'rejected') setError(errorFor(failed.reason));
    }).finally(() => { if (requestRef.current === token) setBusy(''); });
  }, [accountId, chat.id, tab, details]);

  useEffect(() => {
    if (tab !== 'topics' || !details?.isForum) return;
    const token = ++requestRef.current;
    setBusy('load-topics');
    void social.listForumTopics(accountId, chat.id, topicQuery, 100).then((result) => {
      if (requestRef.current === token) setTopics(result);
    }).catch((cause: unknown) => { if (requestRef.current === token) setError(errorFor(cause));
    }).finally(() => { if (requestRef.current === token) setBusy(''); });
  }, [accountId, chat.id, tab, details?.isForum, topicQuery]);

  useEffect(() => {
    if (tab !== 'requests' || !details) return;
    const token = ++requestRef.current;
    setBusy('load-requests');
    void social.listJoinRequests(accountId, chat.id, requestQuery, 100).then((result) => {
      if (requestRef.current === token) setRequests(result);
    }).catch((cause: unknown) => { if (requestRef.current === token) setError(errorFor(cause));
    }).finally(() => { if (requestRef.current === token) setBusy(''); });
  }, [accountId, chat.id, tab, details, requestQuery]);

  async function reloadMembers() {
    setMemberOffset(0);
    setMembers([]);
    setMemberReload((value) => value + 1);
  }

  async function addMembers(event: FormEvent) {
    event.preventDefault();
    const ids = idLines(addMemberIds);
    if (!canInvite || ids.length === 0) return;
    setMemberFailures([]);
    await run('add-members', async () => {
      const failed = await social.addMembers(accountId, chat.id, ids);
      setMemberFailures(failed.map((item) => `${item.id}: ${item.message}`));
      setAddMemberIds('');
      await refreshDetails();
      await reloadMembers();
      setNotice(failed.length ? t('{added}; {failed}.', { added: plural('{count} member added', '{count} members added', ids.length - failed.length), failed: plural('{count} member failed', '{count} members failed', failed.length) }) : t('Members added.'));
    });
  }

  function removeMember(member: ManagedMember) {
    ask({ title: t('Remove member?'), body: t('Remove {name} from {chat}?', { name: '\u2068' + member.user.displayName + '\u2069', chat: '\u2068' + (details?.title ?? t('this chat')) + '\u2069' }), action: async () => {
      await social.removeMember(accountId, chat.id, member.user.id);
      await refreshDetails();
      await reloadMembers();
      setNotice(t('{name} was removed.', { name: '\u2068' + member.user.displayName + '\u2069' }));
    } });
  }

  async function createInvite(event: FormEvent) {
    event.preventDefault();
    if (!canInvite) return;
    const limit = inviteLimit.trim() ? Number.parseInt(inviteLimit, 10) : null;
    const days = inviteDays.trim() ? Number.parseInt(inviteDays, 10) : null;
    if ((limit !== null && (!Number.isFinite(limit) || limit < 1)) || (days !== null && (!Number.isFinite(days) || days < 1))) {
      setError({ code: 'invalid_input', message: t('Member limit and expiration must be positive numbers.') });
      return;
    }
    await run('create-invite', async () => {
      const created = await social.createInviteLink(accountId, chat.id, inviteName.trim() || null,
        days === null ? null : Math.floor(Date.now() / 1000) + days * 86400, limit, inviteApproval);
      setInvites((current) => [created, ...current]);
      setInviteName(''); setInviteLimit(''); setInviteDays(''); setInviteApproval(false);
      setNotice(t('Invite link created.'));
    });
  }

  async function showQr(link: string) {
    if (qrBusy) return;
    setQrBusy(true); setError(null);
    try {
      const result = await social.getInviteQr(accountId, chat.id, link);
      setInviteQr(result);
    } catch (cause) { setError(errorFor(cause)); }
    finally { setQrBusy(false); }
  }

  function revokeInvite(link: ManagedInviteLink) {
    ask({ title: t('Revoke invite link?'), body: t('Revoke {link}? Existing uses of this link may stop working.', { link: '\u2068' + link.link + '\u2069' }), action: async () => {
      await social.revokeInviteLink(accountId, chat.id, link.link);
      setInvites((current) => current.map((item) => item.link === link.link ? { ...item, isRevoked: true } : item));
      setNotice(t('Invite link revoked.'));
    } });
  }

  async function copyInvite(link: string) {
    try {
      await navigator.clipboard.writeText(link);
      setNotice(t('Invite link copied.'));
    } catch {
      setError({ code: 'clipboard_unavailable', message: t('Could not copy the link. Select it and copy manually.') });
    }
  }

  async function createTopic(event: FormEvent) {
    event.preventDefault();
    if (!canTopics || !newTopic.trim()) return;
    await run('create-topic', async () => {
      const topic = await social.createForumTopic(accountId, chat.id, newTopic.trim());
      setTopics((current) => [topic, ...current]);
      setNewTopic('');
      setNotice(t('Topic created.'));
    });
  }

  async function saveTopic(topic: ManagedTopic) {
    if (!canTopics || !editingTitle.trim()) return;
    await run(`topic-${topic.id}`, async () => {
      await social.editForumTopic(accountId, chat.id, topic.id, editingTitle.trim(), null);
      setTopics((current) => current.map((item) => item.id === topic.id ? { ...item, title: editingTitle.trim() } : item));
      setEditingTopic(null);
      setNotice(t('Topic updated.'));
    });
  }

  function deleteTopic(topic: ManagedTopic) {
    ask({ title: t('Delete topic?'), body: t('Delete “{title}” and its forum topic? This cannot be undone.', { title: '\u2068' + topic.title + '\u2069' }), action: async () => {
      await social.deleteForumTopic(accountId, chat.id, topic.id);
      setTopics((current) => current.filter((item) => item.id !== topic.id));
      setNotice(t('Topic deleted.'));
    } });
  }

  async function toggleTopic(topic: ManagedTopic) {
    if (!canTopics) return;
    await run(`topic-${topic.id}`, async () => {
      await social.editForumTopic(accountId, chat.id, topic.id, null, !topic.isClosed);
      setTopics((current) => current.map((item) => item.id === topic.id ? { ...item, isClosed: !item.isClosed } : item));
      setNotice(topic.isClosed ? t('Topic reopened.') : t('Topic closed.'));
    });
  }

  async function requestAction(action: () => Promise<void>, message: string) {
    if (busy) return;
    setBusy('request-action');
    setError(null);
    setNotice('');
    let failure: unknown = null;
    try {
      await action();
    } catch (cause) {
      failure = cause;
    }
    try {
      const result = await social.listJoinRequests(accountId, chat.id, requestQuery, 100);
      setRequests(result);
    } catch (cause) {
      failure ??= cause;
    }
    if (failure) setError(errorFor(failure));
    else setNotice(message);
    setBusy('');
  }

  function renderOverview() {
    if (loadingDetails) return <p className="community-loading">{t("Loading chat details…")}</p>;
    if (!details) return <p className="community-muted">{t("Chat details are unavailable. Management controls remain hidden until the server responds.")}</p>;
    return (
      <>
        <div className="community-summary">
          <div className="community-avatar community-avatar-large" aria-hidden="true">{initials(details.title)}</div>
          <div><h3><bdi>{details.title}</bdi></h3><p><bdi>{details.username ? `@${details.username}` : t('No public username')}</bdi> · {details.membersCount == null ? t('Member count unavailable') : plural('{count} member', '{count} members', details.membersCount)}</p></div>
        </div>
        <form className="community-form" onSubmit={saveOverview}>
          <label>{t("Title")}<input dir="auto" value={title} disabled={!canChangeInfo || Boolean(busy)} onChange={(event) => setTitle(event.target.value)} maxLength={255} /></label>
          <label>{t("Description")}<textarea dir="auto" value={description} disabled={!canChangeInfo || Boolean(busy)} onChange={(event) => setDescription(event.target.value)} maxLength={4096} /></label>
          <label>{t("Username")}<span className="community-input-prefix"><span aria-hidden="true">@</span><input dir="auto" value={username} disabled={!canChangeInfo || Boolean(busy)} onChange={(event) => setUsername(event.target.value)} placeholder={t("optional")} /></span></label>
          <label>{t("Slow mode (seconds)")}<input dir="auto" type="number" min="0" max="86400" value={slowMode} disabled={!canChangeInfo || Boolean(busy)} onChange={(event) => setSlowMode(event.target.value)} /></label>
          {canChangeInfo ? <button type="submit" className="primary-button" disabled={Boolean(busy)}>{t("Save chat settings")}</button> : <p className="community-muted">{t("Chat settings are read-only for this account.")}</p>}
        </form>
        <dl className="community-facts"><div><dt>{t("Chat ID")}</dt><dd>{details.id}</dd></div><div><dt>{t("Invite access")}</dt><dd>{details.joinByRequest ? t('Join requests enabled') : t('Open invite access')}</dd></div><div><dt>{t("Role")}</dt><dd>{details.isCreator ? t('Creator') : details.isAdmin ? t('Administrator') : t('Member')}</dd></div></dl>
        <section className="community-subsection">
          <h3>{t("Welcome messages")}</h3>
          <p className="community-muted">{t("View the member-only welcome messages stored for this chat.")}</p>
          <button type="button" className="secondary-button" disabled={welcomeLoading} onClick={() => void loadWelcomeMessages()}>{welcomeLoading ? t('Loading…') : t('Load welcome messages')}</button>
          {welcomeMessages && (welcomeMessages.length
            ? <ul className="community-list">{welcomeMessages.map((message) => <li className="community-list-row" key={message.id}><div className="community-row-main"><span dir="auto">{message.text || t('No text')}</span><small>{formatDateTime(new Date(message.date * 1000))}</small></div></li>)}</ul>
            : <p className="community-muted">{t("No welcome messages are set.")}</p>)}
        </section>
      </>
    );
  }

  function renderMembers() {
    return (
      <>
        <div className="community-toolbar">
          <label className="community-search">{t("Search members")}<input dir="auto" value={memberQuery} onChange={(event) => { setMemberQuery(event.target.value); setMemberOffset(0); }} placeholder={t("Name, username, or ID")} /></label>
          <label>{t("Filter")}<select value={memberFilter} onChange={(event) => { setMemberFilter(event.target.value); setMemberOffset(0); }}><option value="all">{t("All members")}</option><option value="admins">{t("Administrators")}</option><option value="bots">{t("Bots")}</option><option value="restricted">{t("Restricted")}</option><option value="banned">{t("Banned")}</option></select></label>
        </div>
        {canInvite ? <form className="community-inline-form" onSubmit={addMembers}><label>{t("Add user IDs")}<input dir="auto" value={addMemberIds} onChange={(event) => setAddMemberIds(event.target.value)} placeholder={t("One or more numeric IDs")} /></label><button type="submit" className="secondary-button" disabled={Boolean(busy) || !addMemberIds.trim()}>{t("Add members")}</button></form> : null}
        {memberFailures.length ? <div className="community-partial" role="status"><strong>{t("Some members could not be added.")}</strong><ul>{memberFailures.map((failure) => <li key={failure}>{failure}</li>)}</ul></div> : null}
        {membersLoading && !members.length ? <p className="community-loading">{t("Loading members…")}</p> : null}
        {!membersLoading && !members.length ? <p className="community-muted">{t("No members matched this filter.")}</p> : null}
        <ul className="community-list">{members.map((member) => <MemberRow key={`${member.user.id}:${t(({ owner: 'Owner', administrator: 'Administrator', member: 'Member', restricted: 'Restricted', left: 'Left', banned: 'Banned' })[member.status])}`} member={member} canManage={canManageMembers} busy={Boolean(busy)} onRemove={removeMember} />)}</ul>
        {memberHasMore ? <button type="button" className="secondary-button community-load-more" disabled={membersLoading} onClick={() => setMemberOffset((offset) => offset + 50)}>{membersLoading ? t('Loading…') : t('Load more members')}</button> : null}
      </>
    );
  }

  function renderInvites() {
    return (
      <>
        {primaryInvite ? <div className="community-primary-invite"><span>{t("Primary invite")}</span><code dir="ltr">{primaryInvite}</code><button type="button" className="text-button" onClick={() => void copyInvite(primaryInvite)}>{t("Copy")}</button><button type="button" className="text-button" disabled={qrBusy} onClick={() => void showQr(primaryInvite)}>{t("QR")}</button></div> : null}
        {inviteQr ? <div className="community-qr" role="group" aria-label={t("Invite QR code")}><div className="community-qr-image" role="img" aria-label={t("Invite QR code")} dangerouslySetInnerHTML={{ __html: inviteQr.svg }} /><code dir="ltr">{inviteQr.link}</code><button type="button" className="secondary-button" onClick={() => setInviteQr(null)}>{t("Close QR")}</button></div> : null}
        {canInvite ? <form className="community-form community-invite-form" onSubmit={createInvite}><label>{t("Name (optional)")}<input dir="auto" value={inviteName} onChange={(event) => setInviteName(event.target.value)} maxLength={32} /></label><div className="community-form-grid"><label>{t("Member limit")}<input dir="auto" type="number" min="1" value={inviteLimit} onChange={(event) => setInviteLimit(event.target.value)} placeholder={t("Unlimited")} /></label><label>{t("Expires in days")}<input dir="auto" type="number" min="1" value={inviteDays} onChange={(event) => setInviteDays(event.target.value)} placeholder={t("Never")} /></label></div><label className="community-check"><input dir="auto" type="checkbox" checked={inviteApproval} onChange={(event) => setInviteApproval(event.target.checked)} /> {t("Require join approval")}</label><button type="submit" className="primary-button" disabled={Boolean(busy)}>{t("Create invite link")}</button></form> : null}
        {!invites.length ? <p className="community-muted">{t("No invite links were returned.")}</p> : <ul className="community-list">{invites.map((link) => <li key={link.link} className="community-list-row community-invite-row"><div className="community-row-main"><code dir="ltr">{link.link}</code><span><bdi>{link.name || t('Unnamed')}</bdi> · {plural('{count} use', '{count} uses', link.memberCount ?? 0)}{link.isPrimary ? t(' · primary') : ''}{link.isRevoked ? t(' · revoked') : ''}</span></div><div className="community-row-actions"><button type="button" className="text-button" onClick={() => void copyInvite(link.link)}>{t("Copy")}</button><button type="button" className="text-button" disabled={qrBusy} onClick={() => void showQr(link.link)}>{t("QR")}</button>{canInvite && !link.isRevoked && !link.isPrimary ? <button type="button" className="danger-link" disabled={Boolean(busy)} onClick={() => revokeInvite(link)}>{t("Revoke")}</button> : null}</div></li>)}</ul>}
      </>
    );
  }

  function renderTopics() {
    if (!details?.isForum) return <p className="community-muted">{t("This chat is not a forum, so topics are unavailable.")}</p>;
    return (
      <>
        <label className="community-search">{t("Search topics")}<input dir="auto" value={topicQuery} onChange={(event) => setTopicQuery(event.target.value)} placeholder={t("Topic title")} /></label>
        <p className="community-muted">{t("Topic management only. Opening a topic's message thread and posting into it are not available in this build.")}</p>
        {canTopics ? <form className="community-inline-form" onSubmit={createTopic}><label>{t("New topic")}<input dir="auto" value={newTopic} onChange={(event) => setNewTopic(event.target.value)} maxLength={128} /></label><button type="submit" className="primary-button" disabled={Boolean(busy) || !newTopic.trim()}>{t("Create topic")}</button></form> : null}
        {!topics.length ? <p className="community-muted">{t("No topics found.")}</p> : <ul className="community-list">{topics.map((topic) => <li className="community-list-row" key={topic.id}><div className="community-row-main">{editingTopic === topic.id ? <input dir="auto" value={editingTitle} onChange={(event) => setEditingTitle(event.target.value)} aria-label={t('Title for {title}', { title: topic.title })} /> : <strong><bdi>{topic.title}</bdi></strong>}<span>{topic.isClosed ? t('Closed') : t('Open')} · {plural('{count} unread message', '{count} unread messages', topic.unreadCount)} · {t('Created {date}', { date: dateLabel(topic.createdAt) })}</span></div>{canTopics ? <div className="community-row-actions">{editingTopic === topic.id ? <><button type="button" className="text-button" onClick={() => void saveTopic(topic)}>{t("Save")}</button><button type="button" className="text-button" onClick={() => setEditingTopic(null)}>{t("Cancel")}</button></> : <><button type="button" className="text-button" onClick={() => { setEditingTopic(topic.id); setEditingTitle(topic.title); }}>{t("Edit")}</button><button type="button" className="text-button" onClick={() => void toggleTopic(topic)}>{topic.isClosed ? t('Reopen') : t('Close')}</button><button type="button" className="danger-link" onClick={() => deleteTopic(topic)}>{t("Delete")}</button></>}</div> : null}</li>)}</ul>}
      </>
    );
  }

  function renderRequests() {
    return (
      <>
        <div className="community-toolbar"><label className="community-search">{t("Search requests")}<input dir="auto" value={requestQuery} onChange={(event) => setRequestQuery(event.target.value)} placeholder={t("Name, username, or ID")} /></label>{canReviewRequests ? <div className="community-row-actions"><button type="button" className="secondary-button" disabled={Boolean(busy) || !requests.length} onClick={() => void requestAction(() => social.approveAllJoinRequests(accountId, chat.id), t('All currently listed requests approved; the list was refreshed.'))}>{t("Approve all")}</button><button type="button" className="danger-link" disabled={Boolean(busy) || !requests.length} onClick={() => ask({ title: t('Decline all join requests?'), body: t('Decline every currently listed join request?'), action: () => requestAction(() => social.declineAllJoinRequests(accountId, chat.id), t('All currently listed requests were declined; the list was refreshed.')) })}>{t("Decline all")}</button></div> : null}</div>
        {!requests.length ? <p className="community-muted">{t("No pending join requests.")}</p> : <ul className="community-list">{requests.map((request) => <li className="community-list-row" key={request.user.id}><div className="community-row-main"><strong><bdi>{userLabel(request.user)}</bdi></strong><span>{t('Requested {date}', { date: dateLabel(request.createdAt) })}</span>{request.bio ? <small><bdi>{request.bio}</bdi></small> : null}</div>{canReviewRequests ? <div className="community-row-actions"><button type="button" className="secondary-button" disabled={Boolean(busy)} onClick={() => void requestAction(() => social.approveJoinRequest(accountId, chat.id, request.user.id), t('Request approved; the list was refreshed.'))}>{t("Approve")}</button><button type="button" className="danger-link" disabled={Boolean(busy)} onClick={() => ask({ title: t('Decline join request?'), body: t("Decline {name}'s request?", { name: '\u2068' + request.user.displayName + '\u2069' }), action: () => requestAction(() => social.declineJoinRequest(accountId, chat.id, request.user.id), t('Request declined; the list was refreshed.')) })}>{t("Decline")}</button></div> : null}</li>)}</ul>}
      </>
    );
  }

  return (
    <PanelFrame title={t('Chat info · {title}', { title: '\u2068' + chat.title + '\u2069' })} onClose={onClose}>
      <nav className="community-tabs" aria-label={t("Chat information sections")}>{(['overview', 'members', 'invites', 'topics', 'requests'] as const).map((item) => <button key={item} type="button" className={tab === item ? 'active' : ''} onClick={() => setTab(item)}>{t(({ overview: 'Overview', members: 'Members', invites: 'Invites', topics: 'Topics', requests: 'Requests' })[item])}</button>)}</nav>
      <div className="community-panel-body"><ErrorNotice error={error} />{notice ? <Notice>{t(notice)}</Notice> : null}{tab === 'overview' ? renderOverview() : tab === 'members' ? renderMembers() : tab === 'invites' ? renderInvites() : tab === 'topics' ? renderTopics() : renderRequests()}</div>
      {confirm ? <ConfirmDialog request={confirm} busy={confirmBusy} onCancel={() => setConfirm(null)} onConfirm={() => void confirmAction()} /> : null}
    </PanelFrame>
  );
}
export function ChatInfoPanel(props: { accountId: string; chat: ConversationChat; onClose: () => void; onChanged: (chat: ManagedChat) => void }) {
  return <ChatInfoPanelContent key={`${props.accountId}:${props.chat.id}`} {...props} />;
}


export function CreateChatDialog({ accountId, onClose, onCreated }: {
  accountId: string;
  onClose: () => void;
  onCreated: (chat: ManagedChat) => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const opener = useRef<Element | null>(null);
  const [title, setTitle] = useState('');
  const [about, setAbout] = useState('');
  const [userIds, setUserIds] = useState('');
  const [broadcast, setBroadcast] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ErrorState>(null);
  const [notice, setNotice] = useState('');
  useEffect(() => {
    opener.current = document.activeElement;
    const element = dialog.current;
    if (element && !element.open) element.showModal();
    return () => { if (element?.open) element.close(); if (opener.current instanceof HTMLElement) opener.current.focus(); };
  }, []);
  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy || !title.trim()) return;
    setBusy(true); setError(null); setNotice('');
    try {
      const created = broadcast ? await social.createChannel(accountId, title.trim(), about.trim(), true) : await social.createGroup(accountId, title.trim(), idLines(userIds));
      onCreated(created);
      if (!broadcast && about.trim()) {
        try {
          await social.setChatDescription(accountId, created.id, about.trim());
          setNotice(t('Group created with its description.'));
        } catch (cause) {
          setError(errorFor(cause));
          setNotice(t('The group was created, but its description could not be saved.'));
          return;
        }
      }
      onClose();
    } catch (cause) {
      setError(errorFor(cause));
    } finally {
      setBusy(false);
    }
  }
  return <dialog ref={dialog} className="community-dialog" aria-label={broadcast ? t('New channel') : t('New group')} onCancel={(event) => { event.preventDefault(); if (!busy) onClose(); }}><form onSubmit={submit}><header className="community-dialog-header"><h2>{t(broadcast ? 'New channel' : 'New group')}</h2><button type="button" className="secondary-button" disabled={busy} onClick={onClose}>{t("Close")}</button></header><ErrorNotice error={error} />{notice ? <Notice>{t(notice)}</Notice> : null}<label>{t("Title")}<input dir="auto" autoFocus required value={title} onChange={(event) => setTitle(event.target.value)} maxLength={255} /></label><label>{t("About")}<textarea dir="auto" value={about} onChange={(event) => setAbout(event.target.value)} maxLength={4096} /></label>{!broadcast ? <label>{t("User IDs (optional)")}<textarea dir="auto" value={userIds} onChange={(event) => setUserIds(event.target.value)} placeholder={t("One ID per line")} /></label> : null}<label className="community-check"><input dir="auto" type="checkbox" checked={broadcast} onChange={(event) => setBroadcast(event.target.checked)} /> {t("Create as broadcast channel")}</label><div className="community-actions"><button type="button" className="secondary-button" disabled={busy} onClick={onClose}>{t("Cancel")}</button><button type="submit" className="primary-button" disabled={busy || !title.trim()}>{busy ? t('Creating…') : t(broadcast ? 'Create channel' : 'Create group')}</button></div></form></dialog>;
}

function ProfilePanelContent({ accountId, userId, own = false, onClose, onChat }: {
  accountId: string;
  userId?: string;
  own?: boolean;
  onClose: () => void;
  onChat?: (userId: string) => void;
}) {
  const [profile, setProfile] = useState<ManagedProfile | null>(null);
  const [loading, setLoading] = useState(true);
  const [editing, setEditing] = useState(false);
  const [error, setError] = useState<ErrorState>(null);
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState('');
  const [firstName, setFirstName] = useState('');
  const [lastName, setLastName] = useState('');
  const [bio, setBio] = useState('');
  const [username, setUsername] = useState('');
  const [phone, setPhone] = useState('');
  const [sharePhone, setSharePhone] = useState(false);
  const [reportReason, setReportReason] = useState('spam');
  const [confirm, setConfirm] = useState<ConfirmRequest | null>(null);
  const [confirmBusy, setConfirmBusy] = useState(false);
  const requestRef = useRef(0);
  useEffect(() => {
    const token = ++requestRef.current;
    setLoading(true); setError(null); setNotice(''); setProfile(null);
    const request = own || !userId ? social.getMyProfile(accountId) : social.getUserProfile(accountId, userId);
    void request.then((result) => {
      if (requestRef.current !== token) return;
      setProfile(result);
      const names = splitName(result.user.displayName);
      setFirstName(names.firstName); setLastName(names.lastName); setBio(result.bio ?? ''); setUsername(result.user.username ?? ''); setPhone(result.user.phone ?? '');
    }).catch((cause: unknown) => { if (requestRef.current === token) setError(errorFor(cause));
    }).finally(() => { if (requestRef.current === token) setLoading(false); });
  }, [accountId, userId, own]);

  async function run(actionName: string, action: () => Promise<void>) {
    setBusy(actionName); setError(null); setNotice('');
    try { await action(); } catch (cause) { setError(errorFor(cause)); } finally { setBusy(''); }
  }
  async function save(event: FormEvent) {
    event.preventDefault();
    if (!profile || !own) return;
    await run('save-profile', async () => {
      let next = await social.updateMyProfile(accountId, firstName.trim() || null, lastName.trim() || null, bio.trim() || null);
      const nextUsername = username.trim().replace(/^@/, '');
      const oldUsername = profile.user.username ?? '';
      if (nextUsername !== oldUsername) {
        if (nextUsername && !(await social.checkUsername(accountId, nextUsername))) throw { code: 'username_unavailable', message: t('That username is not available.') } satisfies ApiError;
        next = await social.setMyUsername(accountId, nextUsername || null);
      }
      setProfile(next); setEditing(false); setNotice(t('Profile saved.'));
    });
  }
  function ask(request: ConfirmRequest) { if (!busy && !confirmBusy) setConfirm(request); }
  async function confirmAction() {
    if (!confirm || confirmBusy) return;
    setConfirmBusy(true); setError(null);
    try { await confirm.action(); setConfirm(null); } catch (cause) { setError(errorFor(cause)); setConfirm(null); } finally { setConfirmBusy(false); }
  }
  async function addContact() {
    if (!profile) return;
    const names = splitName(profile.user.displayName);
    await run('add-contact', async () => { await social.addContact(accountId, profile.user.id, names.firstName || profile.user.displayName, names.lastName, phone.trim() || null, sharePhone); setNotice(t('Contact added.')); });
  }
  if (loading) return <PanelFrame title={t("Profile")} onClose={onClose}><div className="community-panel-body"><p className="community-loading">{t("Loading profile…")}</p></div></PanelFrame>;
  return <PanelFrame title={own ? t('My profile') : t('Profile')} onClose={onClose}><div className="community-panel-body"><ErrorNotice error={error} />{notice ? <Notice>{t(notice)}</Notice> : null}{!profile ? <p className="community-muted">{t("Profile unavailable.")}</p> : <><div className="community-profile-heading">{profile.photo && profile.photo.accountId === accountId ? <MediaAssetView accountId={accountId} asset={profile.photo} compact /> : <span className="community-avatar community-avatar-large" aria-hidden="true">{initials(profile.user.displayName)}</span>}<div><h3><bdi>{profile.user.displayName}</bdi></h3><p><bdi>{profile.user.username ? `@${profile.user.username}` : t('No username')}</bdi> · <bdi>{profile.user.id}</bdi></p></div></div>{editing && own ? <form className="community-form" onSubmit={save}><label>{t("First name")}<input dir="auto" required value={firstName} onChange={(event) => setFirstName(event.target.value)} /></label><label>{t("Last name")}<input dir="auto" value={lastName} onChange={(event) => setLastName(event.target.value)} /></label><label>{t("Username")}<input dir="auto" value={username} onChange={(event) => setUsername(event.target.value)} placeholder={t("optional")} /></label><label>{t("Bio")}<textarea dir="auto" value={bio} onChange={(event) => setBio(event.target.value)} maxLength={4096} /></label><div className="community-actions"><button type="submit" className="primary-button" disabled={Boolean(busy)}>{t("Save")}</button><button type="button" className="secondary-button" disabled={Boolean(busy)} onClick={() => setEditing(false)}>{t("Cancel")}</button></div></form> : <><p className="community-bio" dir="auto">{profile.bio || t('No bio.')}</p>{profile.commonChatsCount !== null ? <p className="community-muted">{plural('{count} common chat', '{count} common chats', profile.commonChatsCount)}</p> : null}</>}{own ? <button type="button" className="secondary-button" disabled={Boolean(busy)} onClick={() => setEditing(true)}>{t("Edit profile")}</button> : <div className="community-form"><label>{t("Phone (optional)")}<input dir="auto" value={phone} onChange={(event) => setPhone(event.target.value)} /></label><label className="community-check"><input dir="auto" type="checkbox" checked={sharePhone} onChange={(event) => setSharePhone(event.target.checked)} /> {t("Share phone with contact")}</label><div className="community-actions"><button type="button" className="secondary-button" disabled={Boolean(busy)} onClick={() => void addContact()}>{t("Add contact")}</button>{onChat ? <button type="button" className="secondary-button" onClick={() => onChat(profile.user.id)}>{t("Open chat")}</button> : null}</div><div className="community-danger-box"><button type="button" className="danger-button" disabled={Boolean(busy) || profile.user.isBlocked} onClick={() => ask({ title: t('Block user?'), body: t('Block {name}?', { name: '\u2068' + profile.user.displayName + '\u2069' }), action: async () => { await social.blockUser(accountId, profile.user.id); setProfile((current) => current ? { ...current, user: { ...current.user, isBlocked: true } } : current); setNotice(t('User blocked.')); } })}>{profile.user.isBlocked ? t('Blocked') : t('Block user')}</button><label>{t("Report")}<select value={reportReason} onChange={(event) => setReportReason(event.target.value)}><option value="spam">{t("Spam")}</option><option value="violence">{t("Violence")}</option><option value="pornography">{t("Pornography")}</option><option value="child_abuse">{t("Child abuse")}</option><option value="other">{t("Other")}</option></select></label><button type="button" className="danger-link" disabled={Boolean(busy)} onClick={() => ask({ title: t('Report user?'), body: t('Report {name} for {reason}?', { name: '\u2068' + profile.user.displayName + '\u2069', reason: t(({ spam: 'Spam', violence: 'Violence', pornography: 'Pornography', child_abuse: 'Child abuse', other: 'Other' } as Record<string, string>)[reportReason]) }), action: async () => { await social.reportUser(accountId, profile.user.id, reportReason); setNotice(t('Report submitted.')); } })}>{t("Report")}</button></div></div>}</>}</div>{confirm ? <ConfirmDialog request={confirm} busy={confirmBusy} onCancel={() => setConfirm(null)} onConfirm={() => void confirmAction()} /> : null}</PanelFrame>;
}
export function ProfilePanel(props: { accountId: string; userId?: string; own?: boolean; onClose: () => void; onChat?: (userId: string) => void }) {
  return <ProfilePanelContent key={`${props.accountId}:${props.own ? 'me' : props.userId ?? 'me'}`} {...props} />;
}


function ContactsPanelContent({ accountId, onClose, onOpenChat }: {
  accountId: string;
  onClose: () => void;
  onOpenChat?: (userId: string) => void;
}) {
  const [contacts, setContacts] = useState<ManagedProfile[]>([]);
  const [blocked, setBlocked] = useState<social.ManagedUser[]>([]);
  const [query, setQuery] = useState('');
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<ErrorState>(null);
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState('');
  const [mode, setMode] = useState<'user' | 'phone' | 'import'>('user');
  const [userId, setUserId] = useState('');
  const [firstName, setFirstName] = useState('');
  const [lastName, setLastName] = useState('');
  const [phone, setPhone] = useState('');
  const [sharePhone, setSharePhone] = useState(false);
  const [importLines, setImportLines] = useState('');
  const [confirm, setConfirm] = useState<ConfirmRequest | null>(null);
  const [confirmBusy, setConfirmBusy] = useState(false);
  const searchRef = useRef(0);
  const lastQuery = useRef('');
  async function load() {
    const token = ++searchRef.current;
    setLoading(true); setError(null);
    const results = await Promise.allSettled([social.listContacts(accountId), social.listBlocked(accountId, 0, 100)]);
    if (searchRef.current !== token) return;
    const [contactResult, blockedResult] = results;
    if (contactResult.status === 'fulfilled') setContacts(contactResult.value);
    if (blockedResult.status === 'fulfilled') setBlocked(blockedResult.value.items);
    const failed = results.find((result) => result.status === 'rejected');
    if (failed?.status === 'rejected') setError(errorFor(failed.reason));
    setLoading(false);
  }
  useEffect(() => { void load(); }, [accountId]);
  useEffect(() => {
    const term = query.trim();
    if (!term) {
      if (!lastQuery.current) return;
      lastQuery.current = '';
      void load();
      return;
    }
    lastQuery.current = term;
    const token = ++searchRef.current;
    const timer = window.setTimeout(() => {
      void social.searchContacts(accountId, term).then((result) => { if (searchRef.current === token) setContacts(result); }).catch((cause: unknown) => { if (searchRef.current === token) setError(errorFor(cause)); });
    }, 250);
    return () => window.clearTimeout(timer);
  }, [accountId, query]);
  async function run(actionName: string, action: () => Promise<void>) {
    setBusy(actionName); setError(null); setNotice('');
    try { await action(); } catch (cause) { setError(errorFor(cause)); } finally { setBusy(''); }
  }
  function parseImport(): { phone: string; firstName: string; lastName: string }[] {
    return importLines.split(/\r?\n/).map((line) => line.trim()).filter(Boolean).map((line) => {
      const fields = line.split(/[\t,]/).map((field) => field.trim());
      return { phone: fields[0] ?? '', firstName: fields[1] ?? '', lastName: fields.slice(2).join(' ') };
    }).filter((item) => item.phone && item.firstName);
  }
  async function add(event: FormEvent) {
    event.preventDefault();
    if (mode === 'import') { await importContacts(); return; }
    if (mode === 'user' && !userId.trim()) return;
    if (mode === 'phone' && (!phone.trim() || !firstName.trim())) return;
    await run('add-contact', async () => {
      let message = t('Contact added.');
      if (mode === 'user') await social.addContact(accountId, userId.trim(), firstName.trim(), lastName.trim(), phone.trim() || null, sharePhone);
      else {
        const imported = await social.importPhoneContacts(accountId, [{ phone: phone.trim(), firstName: firstName.trim(), lastName: lastName.trim() }]);
        message = imported.length ? plural('Imported {count} matching contact.', 'Imported {count} matching contacts.', imported.length) : t('No matching Telegram account was found for that phone number.');
      }
      setUserId(''); setFirstName(''); setLastName(''); setPhone(''); setNotice(message); await load();
    });
  }
  async function importContacts() {
    const values = parseImport();
    if (!values.length) { setError({ code: 'invalid_input', message: t('Add at least one line with phone, first name, and optional last name.') }); return; }
    await run('import-contacts', async () => { const imported = await social.importPhoneContacts(accountId, values); setContacts((current) => [...imported, ...current]); setImportLines(''); setNotice(plural('{count} contact imported.', '{count} contacts imported.', imported.length)); });
  }
  function ask(request: ConfirmRequest) { if (!busy && !confirmBusy) setConfirm(request); }
  async function confirmAction() { if (!confirm || confirmBusy) return; setConfirmBusy(true); setError(null); try { await confirm.action(); setConfirm(null); } catch (cause) { setError(errorFor(cause)); setConfirm(null); } finally { setConfirmBusy(false); } }
  function removeContact(profile: ManagedProfile) { ask({ title: t('Remove contact?'), body: t('Remove {name} from contacts?', { name: '\u2068' + profile.user.displayName + '\u2069' }), action: async () => { await social.deleteContacts(accountId, [profile.user.id]); setContacts((current) => current.filter((item) => item.user.id !== profile.user.id)); setNotice(t('Contact removed.')); } }); }
  return <PanelFrame title={t("Contacts")} onClose={onClose}><div className="community-panel-body"><ErrorNotice error={error} />{notice ? <Notice>{t(notice)}</Notice> : null}<div className="community-tabs" role="group" aria-label={t('Contacts')}><button type="button" className={mode === 'user' ? 'active' : ''} aria-pressed={mode === 'user'} onClick={() => setMode('user')}>{t("Add by user ID")}</button><button type="button" className={mode === 'phone' ? 'active' : ''} aria-pressed={mode === 'phone'} onClick={() => setMode('phone')}>{t("Add by phone")}</button><button type="button" className={mode === 'import' ? 'active' : ''} aria-pressed={mode === 'import'} onClick={() => setMode('import')}>{t("Import lines")}</button></div>{mode === 'import' ? <form className="community-form" onSubmit={add}><label>{t("One contact per line")}<span className="community-field-hint">{t("phone, first name, last name")}</span><textarea dir="auto" value={importLines} onChange={(event) => setImportLines(event.target.value)} placeholder={t("+15551234567, Ada, Lovelace")} /></label><button type="submit" className="primary-button" disabled={Boolean(busy)}>{t("Import contacts")}</button></form> : <form className="community-form" onSubmit={add}>{mode === 'user' ? <label>{t("User ID")}<input dir="auto" required value={userId} onChange={(event) => setUserId(event.target.value)} placeholder={t("Numeric Telegram user ID")} /></label> : <label>{t("Phone")}<input dir="auto" required value={phone} onChange={(event) => setPhone(event.target.value)} placeholder={t("E.164 phone number")} /></label>}<label>{t("First name")}<input dir="auto" required value={firstName} onChange={(event) => setFirstName(event.target.value)} /></label><label>{t("Last name")}<input dir="auto" value={lastName} onChange={(event) => setLastName(event.target.value)} /></label>{mode === 'user' ? <><label>{t("Phone (optional)")}<input dir="auto" value={phone} onChange={(event) => setPhone(event.target.value)} /></label><label className="community-check"><input dir="auto" type="checkbox" checked={sharePhone} onChange={(event) => setSharePhone(event.target.checked)} /> {t("Share phone")}</label></> : null}<button type="submit" className="primary-button" disabled={Boolean(busy)}>{busy ? t('Saving…') : t('Add contact')}</button></form>}<label className="community-search">{t("Search contacts")}<input dir="auto" value={query} onChange={(event) => setQuery(event.target.value)} placeholder={t("Name, username, or phone")} /></label>{loading ? <p className="community-loading">{t("Loading contacts…")}</p> : <ul className="community-list">{contacts.map((profile) => <li className="community-list-row" key={profile.user.id}><div className="community-row-main"><strong><bdi>{profile.user.displayName}</bdi></strong><span><bdi>{profile.user.username ? `@${profile.user.username}` : profile.user.phone || profile.user.id}</bdi></span></div><div className="community-row-actions">{onOpenChat ? <button type="button" className="text-button" onClick={() => onOpenChat(profile.user.id)}>{t("Open chat")}</button> : null}<button type="button" className="danger-link" onClick={() => removeContact(profile)}>{t("Remove")}</button></div></li>)}</ul>}{!loading && !contacts.length ? <p className="community-muted">{t("No contacts found.")}</p> : null}<section className="community-subsection"><h3>{t("Blocked")}</h3>{blocked.length ? <ul className="community-list">{blocked.map((user) => <li className="community-list-row" key={user.id}><div className="community-row-main"><strong><bdi>{user.displayName}</bdi></strong><span><bdi>{user.username ? `@${user.username}` : user.id}</bdi></span></div><button type="button" className="secondary-button" disabled={Boolean(busy)} onClick={() => void run(`unblock-${user.id}`, async () => { await social.unblockUser(accountId, user.id); setBlocked((current) => current.filter((item) => item.id !== user.id)); setNotice(t('User unblocked.')); })}>{t("Unblock")}</button></li>)}</ul> : <p className="community-muted">{t("No blocked users.")}</p>}</section></div>{confirm ? <ConfirmDialog request={confirm} busy={confirmBusy} onCancel={() => setConfirm(null)} onConfirm={() => void confirmAction()} /> : null}</PanelFrame>;
}

export function ContactsPanel(props: { accountId: string; onClose: () => void; onOpenChat?: (userId: string) => void }) {
  return <ContactsPanelContent key={props.accountId} {...props} />;
}

export function SocialLauncher({ accountId, onChatCreated, onContacts, onOpenProfile }: {
  accountId: string;
  onChatCreated: (chat: ManagedChat) => void;
  onContacts: () => void;
  onOpenProfile: () => void;
}) {
  const [creating, setCreating] = useState(false);
  return (
    <>
      <div className="community-launcher" role="group" aria-label={t("Community tools")}>
        <span className="community-launcher-label">{t("Community")}</span>
        <button type="button" className="secondary-button" onClick={() => setCreating(true)}>{t("New group or channel")}</button>
        <button type="button" className="secondary-button" onClick={onContacts}>{t("Contacts")}</button>
        <button type="button" className="secondary-button" onClick={onOpenProfile}>{t("My profile")}</button>
      </div>
      {creating ? <CreateChatDialog key={accountId} accountId={accountId} onClose={() => setCreating(false)} onCreated={onChatCreated} /> : null}
    </>
  );
}
