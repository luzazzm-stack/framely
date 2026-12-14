import logoUrl from '../assets/logo.svg';

export function Logo({ size = 30 }: { size?: number }) {
  return <img src={logoUrl} width={size} height={size} alt="" aria-hidden="true" className="logo-img" />;
}
