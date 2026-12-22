import { $, api, endSession, form, setSession, toast } from './ui.js';

function validate(password, confirm) {
  if ([...password].length < 8) throw Error('密码至少需要 8 个字符');
  if (password !== confirm) throw Error('两次输入的密码不一致');
}

function signIn(setup) {
  const el = $('auth-form');
  const { username, password, confirm } = el.elements;
  const submit = el.querySelector('[type=submit]');
  if (setup) {
    $('auth-title').textContent = '设置管理员密码';
    $('auth-help').textContent = '首次使用，请为超级管理员设置密码。此账号可管理所有连接、账号和分组。';
    username.value = 'admin';
    username.readOnly = true;
    password.autocomplete = 'new-password';
    password.placeholder = '至少 8 个字符';
    confirm.disabled = $('auth-confirm').hidden = false;
    submit.textContent = '设置密码并登录';
  }
  $('auth-view').hidden = false;
  (setup ? password : username).focus();
  return new Promise((resolve) => {
    el.onsubmit = async (e) => {
      e.preventDefault();
      if (submit.disabled) return;
      submit.disabled = true;
      $('auth-error').textContent = '';
      try {
        if (setup) validate(password.value, confirm.value);
        const session = setup
          ? await api('setup', { password: password.value })
          : await api('login', { username: username.value.trim(), password: password.value });
        setSession(session.token);
        el.reset();
        $('auth-view').hidden = true;
        resolve(session.user);
      } catch (err) {
        $('auth-error').textContent = err.message;
        password.focus();
        submit.disabled = false;
      }
    };
  });
}

function changePassword() {
  form(
    '修改密码',
    `<label class="field">当前密码
        <input type="password" name="current" autocomplete="current-password" required autofocus>
    </label>
    <label class="field">新密码
        <input type="password" name="password" autocomplete="new-password" placeholder="至少 8 个字符" required>
    </label>
    <label class="field">确认新密码
        <input type="password" name="confirm" autocomplete="new-password" required>
    </label>
    <p class="help">修改后所有会话都需要重新登录。请先保存查询并结束事务。</p>`,
    async ({ current, password, confirm }) => {
      validate(password, confirm);
      await api('password', { current, password });
      endSession();
    },
    '修改并退出',
  );
}

async function logout() {
  try {
    await api('logout', {});
  } catch (err) {
    toast('退出失败，请重试。' + err.message);
    return;
  }
  endSession();
}

export async function authenticate(hasPending) {
  const session = await api('session');
  if (!session.user) setSession(null);
  const user = session.user ?? (await signIn(session.setup));
  $('auth-view').remove();
  $('admin').hidden = $('connect').hidden = !user.admin;
  $('username').textContent = user.username;
  const label = user.username + (user.admin ? '（超级管理员）' : '') + ' · 修改密码';
  $('password').title = label;
  $('password').setAttribute('aria-label', label);
  $('password').onclick = () => {
    if (hasPending()) return toast('请先保存或关闭修改过的查询，并结束事务');
    changePassword();
  };
  $('logout').onclick = () => {
    if (!hasPending()) return logout();
    form(
      '退出登录',
      '<p>退出将丢弃未保存的更改，并关闭未结束的事务。确定退出？</p>',
      logout,
      '退出登录',
    );
  };
  for (const section of document.querySelectorAll('body > header, body > main, body > footer'))
    section.hidden = false;
  return user;
}
