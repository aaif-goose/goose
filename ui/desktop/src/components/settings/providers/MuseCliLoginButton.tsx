import { useEffect, useState } from 'react';
import { defineMessages, useIntl } from '../../../i18n';
import { Button } from '../../ui/button';

const i18n = defineMessages({
  reuseLogin: {
    id: 'museCliLoginButton.reuseLogin',
    defaultMessage: 'Use existing Muse CLI login',
  },
});

export default function MuseCliLoginButton({
  disabled,
  onClick,
}: {
  disabled: boolean;
  onClick: () => void;
}) {
  const intl = useIntl();
  const [isLocal, setIsLocal] = useState(false);

  useEffect(() => {
    window.electron.getAcpConnectionInfo().then(
      (backend) => setIsLocal(backend?.isManagedBackend === true),
      () => setIsLocal(false)
    );
  }, []);

  if (!isLocal) return null;

  return (
    <Button variant="outline" disabled={disabled} onClick={onClick}>
      {intl.formatMessage(i18n.reuseLogin)}
    </Button>
  );
}
