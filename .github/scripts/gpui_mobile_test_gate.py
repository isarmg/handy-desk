"""Reject retired unauthenticated connection code in mobile artifacts."""
MARKER = b'XSCC_MOBILE_TEST_IP_DIRECT_V2'
LEGACY_MARKER = b'XSCC_MOBILE_TEST_LAN_DIRECT_V1'


def reject_unauthenticated_artifact(binary):
    if MARKER in binary or LEGACY_MARKER in binary:
        raise ValueError('Mobile binary contains retired unauthenticated connection capability')
