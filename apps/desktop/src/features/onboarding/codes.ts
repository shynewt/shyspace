/** Any version's codes, so an older one still reaches the core, which says why it no longer works. */
const INVITE_CODE = /^shy\d+_/;
const LINK_CODE = /^shyl\d+_/;

export function isInviteCode(text: string): boolean {
  return INVITE_CODE.test(text.trim());
}

export function isLinkCode(text: string): boolean {
  return LINK_CODE.test(text.trim());
}
