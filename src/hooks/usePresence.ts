import { useConversations } from '../ConversationProvider';

export function usePresence(accountId: string, activeChatId: number | null) {
  const workspace = useConversations();
  if (workspace.accountId !== accountId || activeChatId === null) return null;
  return workspace.presence.get(activeChatId) ?? null;
}
