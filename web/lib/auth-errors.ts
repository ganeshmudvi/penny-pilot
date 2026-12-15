/** Short error codes the API puts on /login?error= and /settings?link_error= after a provider round trip. */
const MESSAGES: Record<string, string> = {
  provider_denied: "The sign-in was cancelled or declined at the provider, so nothing changed. You can try again whenever you like.",
  state_mismatch: "That sign-in was started in a different browser or tab, so it was stopped for your safety. Start again from here.",
  state_expired: "That sign-in link has expired or was already used. Start a new one from here.",
  provider_rejected: "The provider’s response couldn’t be verified, so nothing was changed. Please try again.",
  provider_unreachable: "We couldn’t reach the provider. Check your connection and try again in a moment.",
  provider_misconfigured: "This provider isn’t set up correctly on the server. Ask the administrator to check its configuration.",
  unknown_provider: "That sign-in option isn’t available on this server.",
  link_required: "An account with this email already exists. To keep it safe, sign-in providers aren’t merged automatically. Sign in with your password, then link the provider under Settings → Sign-in methods.",
  email_unverified: "The provider hasn’t confirmed that email address is yours, so we didn’t create an account with it. Verify the address with the provider, or sign up with a password instead.",
  verify_email_first: "Please confirm your email address first (we sent you a link), then link a sign-in provider. It keeps someone else from claiming your address.",
  signup_disabled: "Sign-ups are switched off on this server. Ask the administrator to add you.",
  email_required: "The provider didn’t share an email address, and we need one to create your account.",
  identity_in_use: "That provider account is already linked to a different user here. Unlink it there first, or use another account.",
  signin_required: "Sign in first, then link the provider from Settings.",
  bad_callback: "The provider’s reply was incomplete. Please try again.",
  server_error: "Something went wrong on our side. Please try again.",
};

export function authErrorMessage(code: string | null): string | null {
  if (!code) return null;
  return MESSAGES[code] ?? "The sign-in couldn’t be completed. Please try again.";
}
