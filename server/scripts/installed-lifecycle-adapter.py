"""Handy Desk Server assertions for XSSI's real installed lifecycle gate (no database fixtures)."""
import json
import secrets
import uuid

PRODUCT = 'handy-desk-server'
SERVICES = ('handy-desk-server.service',)
ACCOUNT = 'isarmg-handy-desk-server'
RETAINED_FILES = ('state/management.sqlite3', 'state/secrets.json')


def configure(config, root, shared, port):
    config.update(bind=f'127.0.0.1:{port}', development=False)


def api(request, path, method='GET', body=None, csrf=None, bearer=None, *, client=False):
    headers = {'Content-Type': 'application/json'}
    if csrf:
        headers['X-CSRF-Token'] = csrf
    if bearer:
        headers['Authorization'] = f'Bearer {bearer}'
    status, response = request(path, method, None if body is None else json.dumps(body).encode(),
                               headers, client=client)
    if status not in (200, 201):
        raise RuntimeError('Unexpected business API status')
    return json.loads(response)


def exercise(request, session, sensitive, require):
    username = 'lifecycle.user@example.test'
    password = secrets.token_urlsafe(32)
    sensitive.append(password)
    credentials = {'username': username, 'password': password}
    user = api(request, '/api/v1/users', 'POST', credentials, session['csrf_token'])
    require(user['username'] == username and user['account_id'] and user['created_at'],
            'User creation differs')
    require(api(request, '/api/v1/users') == [user], 'User list differs')
    credential = secrets.token_hex(32)
    sensitive.append(credential)
    installation_id = str(uuid.uuid4())
    device = api(request, '/device-management/v4/account/enroll', 'POST', {
        **credentials, 'installation_id': installation_id, 'credential': credential,
        'name': 'Lifecycle controller', 'role': 'controller',
    }, client=True)
    require(device['installation_id'] == installation_id and device['device_id'],
            'Client enrollment differs')
    require(api(request, '/device-management/v4/identity', bearer=credential, client=True) == device,
            'Client binding differs')
    return {'user': user, 'device': device, 'credential': credential}


def persisted(request, session, state, require):
    current = api(request, '/api/v1/auth/session')
    require(current['authenticated'] is True and current['user_id'] == session['user_id'],
            'Administrator session did not survive restart')
    require(api(request, '/api/v1/users') == [state['user']], 'User did not survive restart')
    require(api(request, '/device-management/v4/identity', bearer=state['credential'], client=True) == state['device'],
            'Client binding did not survive restart')


def retained(root, shared, state, require):
    require(all((root / name).is_file() for name in RETAINED_FILES),
            'Operator uninstall did not retain the database and instance secrets')
