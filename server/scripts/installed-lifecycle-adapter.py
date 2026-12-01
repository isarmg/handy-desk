"""Handy Desk Server assertions for XSSI's real installed lifecycle gate (no database fixtures)."""
import json
import secrets

PRODUCT = 'handy-desk-server'
SERVICES = ('handy-desk-server.service',)
ACCOUNT = 'isarmg-handy-desk-server'
RETAINED_FILES = ('state/management.sqlite3', 'state/secrets.json')


def configure(config, root, shared, port):
    config.update(bind=f'127.0.0.1:{port}', development=False)


def api(request, path, method='GET', body=None, csrf=None, bearer=None):
    headers = {'Content-Type': 'application/json'}
    if csrf:
        headers['X-CSRF-Token'] = csrf
    if bearer:
        headers['Authorization'] = f'Bearer {bearer}'
    status, response = request(path, method, None if body is None else json.dumps(body).encode(), headers)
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
    account = api(request, '/api/v1/account/login', 'POST', credentials)
    token = account['token']
    sensitive.append(token)
    require(account['username'] == username, 'Account login differs')
    require(api(request, '/api/v1/account', bearer=token) == {'username': username},
            'Account session differs')
    return {'user': user, 'token': token}


def persisted(request, session, state, require):
    current = api(request, '/api/v1/auth/session')
    require(current['authenticated'] is True and current['user_id'] == session['user_id'],
            'Administrator session did not survive restart')
    require(api(request, '/api/v1/users') == [state['user']], 'User did not survive restart')
    require(api(request, '/api/v1/account', bearer=state['token']) == {'username': state['user']['username']},
            'Account session did not survive restart')


def retained(root, shared, state, require):
    require(all((root / name).is_file() for name in RETAINED_FILES),
            'Operator uninstall did not retain the database and instance secrets')
