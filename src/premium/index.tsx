import type { FC } from 'react';
export { RoleInsightPanel } from '../components/profile/RoleInsightPanel';
export { NegotiationCoachingCard } from '../components/negotiation/NegotiationCoachingCard';
export { default as ModesSettings } from '../components/settings/ModesSettings';

// Compatibility exports for upstream-only UI surfaces. The MyCue build uses
// the local engines and has no upstream promotion or sharing workflow.
const Unavailable: FC<any> = () => null;
export const PREMIUM_ADS_AVAILABLE = false;
export const ProfileVisualizer = Unavailable;
export const ProfileFeatureToaster = Unavailable;
export const JDAwarenessToaster = Unavailable;
export const RemoteCampaignToaster = Unavailable;
export const NativelyApiPromoToaster = Unavailable;
export const MaxUltraUpgradeToaster = Unavailable;
export const AutoAnswerModelCard = Unavailable;
export const AutoAnswerAccessDialog = Unavailable;
export const AutoAnswerOfferCard = Unavailable;
export const AutoAnswerStopSharingDialog = Unavailable;
