<div class="xpanel-service text-left">
    <div class="row">
        <div class="col-sm-6">
            <p><span class="text-muted">{$xpanelText.domain|escape}</span><br><bdi dir="ltr">{$xpanelDomain|escape}</bdi></p>
            <p><span class="text-muted">{$xpanelText.username|escape}</span><br><bdi dir="ltr">{$xpanelUsername|escape}</bdi></p>
            <p><span class="text-muted">{$xpanelText.server|escape}</span><br><bdi dir="ltr">{$xpanelServer|escape}</bdi></p>
        </div>
        <div class="col-sm-6">
            {foreach $xpanelMeters as $name => $meter}
                <p>
                    <span class="text-muted">{$xpanelText[$name]|escape}</span><br>
                    {if $xpanelMeasured}
                        <bdi dir="ltr">{$meter.used|escape}</bdi>
                        {if $meter.limit}{$xpanelText.of|escape} <bdi dir="ltr">{$meter.limit|escape}</bdi>{else}({$xpanelText.unlimited|escape}){/if}
                    {else}
                        {$xpanelText.notMeasured|escape}
                    {/if}
                </p>
                {if $xpanelMeasured && $meter.percent !== null}
                    <div class="progress" role="progressbar" aria-label="{$xpanelText[$name]|escape}" aria-valuemin="0" aria-valuemax="100" aria-valuenow="{$meter.percent}">
                        <div class="progress-bar{if $meter.percent >= 90} bg-danger progress-bar-danger{/if}" style="width: {$meter.percent}%"></div>
                    </div>
                {/if}
            {/foreach}
            {if $xpanelMeasured}<p class="text-muted"><small>{$xpanelText.measured|escape}: <bdi dir="ltr">{$xpanelMeasured|escape}</bdi></small></p>{/if}
        </div>
    </div>
    {if $xpanelActive}
        <p>
            <a class="btn btn-primary" href="{$xpanelSignIn|escape}" target="_blank" rel="noopener">{$xpanelText.signIn|escape}</a>
            <a class="btn btn-default btn-secondary" href="{$xpanelWebmail|escape}" target="_blank" rel="noopener">{$xpanelText.webmail|escape}</a>
        </p>
    {else}
        <p>{$xpanelText.notActive|escape}</p>
    {/if}
</div>
