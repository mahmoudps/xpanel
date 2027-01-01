<?php

/**
 * WiseCP server module for xPanel: hosting accounts and sign-in, through the billing connection of
 * the server (xWHM, Billing systems).
 */

namespace WISECP\Modules\Servers;

use Exception;
use ServerModule;
use Xpanel\Billing\Client;
use Xpanel\Billing\ClientError;

require_once __DIR__ . '/lib/Client.php';

class Xpanel extends ServerModule
{
    private array $record = [];

    protected function define_server_info(array $server = []): void
    {
        $this->record = $server;
    }

    /** Runs one action. The client checks the certificate always, whatever the server's settings say. */
    private function send(string $action, array $fields = []): array
    {
        try {
            return (new Client(
                (string) ($this->record['hostname'] ?? ''),
                (int) ($this->record['port'] ?? 0),
                (string) ($this->record['access_hash'] ?? ''),
                'wisecp',
                $this->lang,
                fn (string $action, array $sent, array $answer, bool $done) => $this->save_log($action, $sent, $answer)
            ))->call($action, $fields);
        } catch (ClientError $e) {
            throw new Exception($e->getMessage());
        }
    }

    /** One action on the account of the service. The panel checks that the domain is the account's own. */
    private function onAccount(string $action, array $fields = []): array
    {
        $username = (string) ($this->options['config']['user'] ?? '');
        if ($username === '') {
            throw new Exception($this->lang['errorNoUsername']);
        }
        return $this->send($action, $fields + ['username' => $username, 'domain' => $this->options['domain'] ?? '']);
    }

    public function test_connect(): array|bool
    {
        $this->send('TestConnection');
        return true;
    }

    /** The plans of the server, by name: a product may be sold on several servers. */
    public function product_configuration(array $data = []): array
    {
        $plan = (string) ($data['plan'] ?? '');
        try {
            $plans = $this->record ? $this->send('ListPackages')['packages'] : [];
        } catch (Exception) {
            // The product stays open to an edit while its server does not answer.
            $plans = [];
        }
        $field = [
            'name' => $this->lang['package'],
            'description' => $this->lang['packageHint'],
            'value' => $plan,
        ];
        return ['plan' => $plans
            ? $field + ['type' => 'dropdown', 'options' => array_combine($plans, $plans)]
            : $field + ['type' => 'text']];
    }

    public function save_product_configuration(array &$values): void
    {
        $values['plan'] = trim((string) ($values['plan'] ?? ''));
        if ($values['plan'] === '') {
            throw new Exception($this->lang['errorNoPackage']);
        }
    }

    /**
     * The name and the password are kept before the request. The queue may run this twice, and the
     * panel takes the second request as done only with the same name, domain, plan and password.
     */
    public function create(): array|bool
    {
        $domain = strtolower(trim((string) ($this->options['domain'] ?? '')));
        if ($domain === '') {
            throw new Exception($this->lang['errorNoDomain']);
        }
        $kept = $this->options['config'] ?? [];
        $username = ($kept['user'] ?? '') ?: Client::username($domain);
        $password = ($kept['password'] ?? '') !== '' ? $this->decode_str($kept['password']) : Client::password();
        $config = ['user' => $username, 'password' => $this->encode_str($password)];
        $this->options['config'] = $config + $kept;
        $this->save_options();
        $this->send('CreateAccount', [
            'username' => $username,
            'domain' => $domain,
            'password' => $password,
            'package' => $this->options['creation_info']['plan'] ?? '',
            'email' => $this->user['email'] ?? '',
        ]);
        if (method_exists($this, 'account_claim')) {
            $config['account_claim'] = $this->account_claim($username);
        }
        return ['config' => $config, 'ip' => $this->record['ip'] ?? ''];
    }

    public function suspend(): bool
    {
        $this->onAccount('SuspendAccount');
        return true;
    }

    public function unsuspend(): bool
    {
        $this->onAccount('UnsuspendAccount');
        return true;
    }

    public function cancel(): bool
    {
        $this->onAccount('TerminateAccount');
        return true;
    }

    public function upgrade(array $new_product = []): bool
    {
        // A row of a table has it as JSON text, as an add-on does; the API gives it as an array.
        $chosen = $new_product['module_data'] ?? [];
        $chosen = is_string($chosen) ? json_decode($chosen, true) : $chosen;
        $plan = (string) ($chosen['plan'] ?? '');
        if ($plan === '') {
            throw new Exception($this->lang['errorNoPackage']);
        }
        $this->onAccount('ChangePackage', ['package' => $plan]);
        return true;
    }

    public function change_password(string $password): bool
    {
        $this->onAccount('ChangePassword', ['password' => $password]);
        $this->options['config']['password'] = $this->encode_str($password);
        $this->save_options();
        return true;
    }

    /** A link that opens the account once, within a minute. */
    public function sso_panel_login(): string
    {
        return $this->onAccount('SignIn')['url'];
    }

    /** xWHM asks for the administrator's own sign-in. */
    public function sso_root_panel_login(): string
    {
        return Client::panelUrl((string) ($this->record['hostname'] ?? ''), (int) ($this->record['port'] ?? 0) ?: Client::PORT);
    }
}
