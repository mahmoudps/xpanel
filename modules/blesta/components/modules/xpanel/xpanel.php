<?php

/**
 * Blesta module for xPanel: hosting accounts and sign-in, through the billing connection of the
 * server (xWHM, Billing systems).
 */

use Xpanel\Billing\Client;
use Xpanel\Billing\ClientError;

require_once __DIR__ . '/lib/Client.php';

class Xpanel extends Module
{
    private const VIEWS = 'components' . DS . 'modules' . DS . 'xpanel' . DS;

    public function __construct()
    {
        Language::loadLang('xpanel', null, __DIR__ . DS . 'language' . DS);
        $this->loadConfig(__DIR__ . DS . 'config.json');
        Loader::loadComponents($this, ['Input']);
    }

    private function text(string $key): string
    {
        return Language::_("Xpanel.$key", true);
    }

    private function refuse(string $field, string $why): void
    {
        $this->Input->setErrors([$field => ['invalid' => $why]]);
    }

    /** Runs one action on a server, or sets the error Blesta shows and answers null. */
    private function send(?object $row, string $action, array $fields = []): ?array
    {
        if (!$row) {
            $this->refuse('module_row', $this->text('errorNoServer'));
            return null;
        }
        $language = str_starts_with((string) Configure::get('Blesta.language'), 'ar') ? 'ar' : 'en';
        $host = (string) $row->meta->host_name;
        try {
            return (new Client(
                $host,
                (int) $row->meta->port,
                (string) $row->meta->token,
                'blesta',
                require __DIR__ . "/lib/$language.php",
                function (string $action, array $sent, array $answer, bool $done) use ($host): void {
                    $this->log("$host|$action", json_encode($sent), 'input', true);
                    $this->log("$host|$action", json_encode($answer), 'output', $done);
                }
            ))->call($action, $fields);
        } catch (ClientError $e) {
            $this->refuse('api', $e->getMessage());
            return null;
        }
    }

    /**
     * One action on the account of a service. The panel checks that the domain is the account's own.
     * A service without the mark never had an account, so its username may be another customer's.
     */
    private function onAccount(object $service, string $action, array $fields = []): ?array
    {
        $kept = $this->serviceFieldsToObject($service->fields);
        if (empty($kept->xpanel_made)) {
            $this->refuse('api', $this->text('errorNoAccount'));
            return null;
        }
        return $this->send($this->getModuleRow(), $action, $fields + [
            'username' => $kept->xpanel_username ?? '',
            'domain' => $kept->xpanel_domain ?? '',
        ]);
    }

    private function show(string $view, array $values): string
    {
        $this->view = new View($view, 'default');
        $this->view->base_uri = $this->base_uri;
        $this->view->setDefaultView(self::VIEWS);
        Loader::loadHelpers($this->view, ['Form', 'Html', 'Widget']);
        foreach ($values as $name => $value) {
            $this->view->set($name, $value);
        }
        return $this->view->fetch();
    }

    // ---- Servers ----

    public function manageModule($module, array &$vars)
    {
        return $this->show('manage', ['module' => $module]);
    }

    public function manageAddRow(array &$vars)
    {
        return $this->show('row', ['title' => 'addServer', 'vars' => (object) ($vars + ['port' => Client::PORT])]);
    }

    public function manageEditRow($module_row, array &$vars)
    {
        return $this->show('row', ['title' => 'editServer', 'vars' => (object) ($vars ?: (array) $module_row->meta)]);
    }

    /** A server is saved only after it answered with this token. */
    public function addModuleRow(array &$vars)
    {
        $meta = [
            'server_name' => trim((string) ($vars['server_name'] ?? '')) ?: trim((string) ($vars['host_name'] ?? '')),
            'host_name' => trim((string) ($vars['host_name'] ?? '')),
            'port' => (int) ($vars['port'] ?? 0) ?: Client::PORT,
            'token' => trim((string) ($vars['token'] ?? '')),
        ];
        if ($this->send((object) ['meta' => (object) $meta], 'TestConnection') === null) {
            return;
        }
        return $this->kept($meta, 'token');
    }

    public function editModuleRow($module_row, array &$vars)
    {
        $vars['token'] = trim((string) ($vars['token'] ?? '')) ?: $module_row->meta->token;
        return $this->addModuleRow($vars);
    }

    public function getGroupOrderOptions()
    {
        return ['first' => $this->text('serverOrder')];
    }

    /** The values as Blesta stores them, one of them encrypted. */
    private function kept(array $values, string $secret): array
    {
        return array_map(
            fn ($key, $value) => ['key' => $key, 'value' => $value, 'encrypted' => (int) ($key === $secret)],
            array_keys($values),
            $values
        );
    }

    // ---- Packages ----

    public function getPackageFields($vars = null)
    {
        $rows = (int) ($vars->module_row ?? 0) > 0
            ? [$this->getModuleRow($vars->module_row)]
            : $this->getModuleRows(($vars->module_group ?? '') ?: null);
        $listed = $this->send($rows[0] ?? null, 'ListPackages')['packages'] ?? [];
        $fields = new ModuleFields();
        $label = $fields->label($this->text('package'), 'xpanel_package');
        $label->attach($fields->fieldSelect(
            'meta[package]',
            array_combine($listed, $listed),
            ((array) ($vars->meta ?? []))['package'] ?? null,
            ['id' => 'xpanel_package', 'class' => 'form-select']
        ));
        $label->attach($fields->tooltip($this->text('packageHint')));
        $fields->setField($label);
        return $fields;
    }

    public function addPackage(?array $vars = null)
    {
        $package = trim((string) ($vars['meta']['package'] ?? ''));
        if ($package === '') {
            $this->refuse('meta[package]', $this->text('errorNoPackage'));
            return;
        }
        return $this->kept(['package' => $package], '');
    }

    public function editPackage($package, ?array $vars = null)
    {
        return $this->addPackage($vars);
    }

    // ---- Services ----

    public function getClientAddFields($package, $vars = null)
    {
        $fields = new ModuleFields();
        $label = $fields->label($this->text('domain'), 'xpanel_domain');
        $label->attach($fields->fieldText(
            'xpanel_domain',
            $vars->xpanel_domain ?? $vars->domain ?? null,
            ['id' => 'xpanel_domain', 'class' => 'form-control', 'dir' => 'ltr']
        ));
        $fields->setField($label);
        return $fields;
    }

    /** The customer names no username: one of another customer would reach that customer's account. */
    public function getAdminAddFields($package, $vars = null)
    {
        $fields = $this->getClientAddFields($package, $vars);
        $label = $fields->label($this->text('username'), 'xpanel_username');
        $attributes = ['id' => 'xpanel_username', 'class' => 'form-control', 'dir' => 'ltr'];
        $label->attach($fields->fieldText('xpanel_username', $vars->xpanel_username ?? null, $attributes));
        $label->attach($fields->tooltip($this->text('usernameHint')));
        $fields->setField($label);
        $label = $fields->label($this->text('password'), 'xpanel_password');
        $attributes = ['id' => 'xpanel_password', 'class' => 'form-control', 'autocomplete' => 'new-password'];
        $label->attach($fields->fieldPassword('xpanel_password', $attributes));
        $label->attach($fields->tooltip($this->text('passwordHint')));
        $fields->setField($label);
        return $fields;
    }

    public function getAdminEditFields($package, $vars = null)
    {
        return $this->getAdminAddFields($package, $vars);
    }

    public function validateService($package, ?array $vars = null)
    {
        if (trim((string) ($vars['xpanel_domain'] ?? '')) === '') {
            $this->refuse('xpanel_domain', $this->text('errorNoDomain'));
            return false;
        }
        return true;
    }

    private function signedIn(string $who): bool
    {
        Loader::loadComponents($this, ['Session']);
        return (int) $this->Session->read("blesta_{$who}_id") > 0;
    }

    /** Staff who record an active service without the module say that its account is there already. */
    private function recorded(array $vars, string $status): bool
    {
        return $status === 'active' && ($vars['use_module'] ?? '') !== 'true' && $this->signedIn('staff');
    }

    /**
     * The username staff gave, or one that is made: an order may carry any field. A waiting order is
     * carried out with nobody signed in, and then has the username that was kept for it.
     */
    private function username(array $vars, string $domain): string
    {
        $carriedOut = ($vars['use_module'] ?? '') === 'true' && !$this->signedIn('client');
        $given = $carriedOut || $this->signedIn('staff') ? strtolower(trim((string) ($vars['xpanel_username'] ?? ''))) : '';
        return $given ?: Client::username($domain);
    }

    /**
     * An order that waits keeps its username and password, so an order that is sent again asks for the
     * same account. The panel makes it once, and refuses a username or a domain that is taken.
     */
    public function addService($package, ?array $vars = null, $parent_package = null, $parent_service = null, $status = 'pending')
    {
        if (!$this->validateService($package, $vars)) {
            return;
        }
        $domain = strtolower(trim((string) $vars['xpanel_domain']));
        $fields = [
            'xpanel_domain' => $domain,
            'xpanel_username' => $this->username($vars, $domain),
            'xpanel_password' => (string) ($vars['xpanel_password'] ?? '') ?: Client::password(),
        ];
        if (($vars['use_module'] ?? '') === 'true') {
            Loader::loadModels($this, ['Clients']);
            $client = $this->Clients->get($vars['client_id'] ?? 0);
            $made = $this->send($this->getModuleRow(), 'CreateAccount', [
                'username' => $fields['xpanel_username'],
                'domain' => $domain,
                'password' => $fields['xpanel_password'],
                'package' => $package->meta->package ?? '',
                'email' => $client->email ?? '',
            ]);
            if ($made === null) {
                return;
            }
            $fields['xpanel_made'] = 1;
        } elseif ($this->recorded($vars, $status)) {
            $fields['xpanel_made'] = 1;
        }
        return $this->kept($fields, 'xpanel_password');
    }

    /**
     * With the module, the password alone changes: xPanel itself changes the domain and the username.
     * Without it, staff alone correct what is kept of them.
     */
    public function editService($package, $service, array $vars = [], $parent_package = null, $parent_service = null)
    {
        $now = $this->serviceFieldsToObject($service->fields);
        $fields = [];
        foreach (['xpanel_domain', 'xpanel_username', 'xpanel_password'] as $key) {
            $fields[$key] = trim((string) ($vars[$key] ?? '')) ?: ($now->$key ?? '');
        }
        $carriedOut = ($vars['use_module'] ?? '') === 'true';
        if ($carriedOut || !$this->signedIn('staff')) {
            foreach (['xpanel_domain', 'xpanel_username'] as $key) {
                if ($fields[$key] !== ($now->$key ?? '')) {
                    $this->refuse($key, $this->text('errorInPanel'));
                    return;
                }
            }
        }
        if ($carriedOut) {
            if (
                $fields['xpanel_password'] !== ($now->xpanel_password ?? '')
                && $this->onAccount($service, 'ChangePassword', ['password' => $fields['xpanel_password']]) === null
            ) {
                return;
            }
        }
        if (!empty($now->xpanel_made) || $this->recorded($vars, $service->status)) {
            $fields['xpanel_made'] = 1;
        }
        return $this->kept($fields, 'xpanel_password');
    }

    public function suspendService($package, $service, $parent_package = null, $parent_service = null)
    {
        $this->onAccount($service, 'SuspendAccount', ['reason' => $service->suspension_reason ?? '']);
        return null;
    }

    public function unsuspendService($package, $service, $parent_package = null, $parent_service = null)
    {
        $this->onAccount($service, 'UnsuspendAccount');
        return null;
    }

    public function cancelService($package, $service, $parent_package = null, $parent_service = null)
    {
        $this->onAccount($service, 'TerminateAccount');
        return null;
    }

    public function changeServicePackage($package_from, $package_to, $service, $parent_package = null, $parent_service = null)
    {
        if (($package_from->meta->package ?? '') !== ($package_to->meta->package ?? '')) {
            $this->onAccount($service, 'ChangePackage', ['package' => $package_to->meta->package ?? '']);
        }
        return null;
    }

    // ---- The page of a service ----

    public function getAdminServiceTabs($service)
    {
        return ['tabAccount' => $this->text('account')];
    }

    public function getClientServiceTabs($service)
    {
        return ['tabAccount' => ['name' => $this->text('account'), 'icon' => 'fas fa-server']];
    }

    /** Sign-in and the password, for the customer and the staff. The link opens the account once. */
    public function tabAccount($package, $service, ?array $get = null, ?array $post = null, ?array $files = null)
    {
        $active = $service->status === 'active';
        $link = null;
        if ($active && isset($post['sign_in'])) {
            $link = $this->onAccount($service, 'SignIn')['url'] ?? null;
        } elseif ($active && isset($post['change_password'])) {
            $this->changePassword($service, (string) ($post['new_password'] ?? ''));
        }
        return $this->show('tab_account', [
            'active' => $active,
            'link' => $link,
            'fields' => $this->serviceFieldsToObject($service->fields),
            'host' => $this->getModuleRow()->meta->host_name ?? '',
        ]);
    }

    private function changePassword(object $service, string $password): void
    {
        if (strlen($password) < 8) {
            $this->refuse('new_password', $this->text('errorNoPassword'));
            return;
        }
        if ($this->onAccount($service, 'ChangePassword', ['password' => $password]) === null) {
            return;
        }
        Loader::loadModels($this, ['Services']);
        $kept = ['key' => 'xpanel_password', 'value' => $password, 'encrypted' => 'true'];
        $this->Services->editField($service->id, $kept);
        $this->setMessage('success', $this->text('passwordChanged'));
    }
}
