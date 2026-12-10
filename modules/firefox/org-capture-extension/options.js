///////////////////////////////////////////////////////////////////////////////////
// Copyright (c) 2015-2017 Konstantin Kliakhandler				 //
// 										 //
// Permission is hereby granted, free of charge, to any person obtaining a copy	 //
// of this software and associated documentation files (the "Software"), to deal //
// in the Software without restriction, including without limitation the rights	 //
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell	 //
// copies of the Software, and to permit persons to whom the Software is	 //
// furnished to do so, subject to the following conditions:			 //
// 										 //
// The above copyright notice and this permission notice shall be included in	 //
// all copies or substantial portions of the Software.				 //
// 										 //
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR	 //
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,	 //
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE	 //
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER	 //
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, //
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN	 //
// THE SOFTWARE.								 //
///////////////////////////////////////////////////////////////////////////////////


// DYNAMIC EXTRA-TEMPLATE ROWS

function templateRow(label, key) {
    var tr = document.createElement('tr');

    var numberTd = document.createElement('td');
    numberTd.className = 'rowNumber';
    tr.appendChild(numberTd);

    var labelTd = document.createElement('td');
    var labelInput = document.createElement('input');
    labelInput.className = 'templateLabel';
    labelInput.placeholder = 'TODO';
    labelInput.value = label || '';
    labelTd.appendChild(labelInput);
    tr.appendChild(labelTd);

    var keyTd = document.createElement('td');
    var keyInput = document.createElement('input');
    keyInput.className = 'templateKey';
    keyInput.placeholder = 't';
    keyInput.value = key || '';
    keyTd.appendChild(keyInput);
    tr.appendChild(keyTd);

    var removeTd = document.createElement('td');
    var removeButton = document.createElement('button');
    removeButton.textContent = 'Remove';
    removeButton.addEventListener('click', function() {
        tr.remove();
        renumberTemplates();
    });
    removeTd.appendChild(removeButton);
    tr.appendChild(removeTd);

    return tr;
}

function renumberTemplates() {
    document.querySelectorAll('#extraTemplates tbody tr').forEach(function(row, index) {
        var cell = row.querySelector('.rowNumber');
        cell.textContent = index + 1;
        if (index < 6) {
            cell.classList.remove('noShortcut');
            cell.title = 'Bound to the "Capture with template #' + (index + 1) + '" command';
        } else {
            cell.classList.add('noShortcut');
            cell.title = 'No shortcut command exists for this slot; add one in manifest.json';
        }
    });
}

function addTemplateRow(label, key) {
    document.querySelector('#extraTemplates tbody').appendChild(templateRow(label, key));
    renumberTemplates();
}

// Saves options to chrome.storage.sync.
function save_options() {
    var selTemp = document.getElementById('selTemplate').value.trim() || 'l';
    var unselTemp = document.getElementById('unselTemplate').value.trim() || 'l';
    var NewStyleP = document.getElementById('useNewStyle').checked;
    var debugP = document.getElementById('debug').checked;
    var overlayP = document.getElementById('overlay').checked;

    var extraTemplates = [];
    document.querySelectorAll('#extraTemplates tbody tr').forEach(function(row) {
        var key = row.querySelector('.templateKey').value.trim();
        if (!key)
            return;
        extraTemplates.push({
            label: row.querySelector('.templateLabel').value.trim(),
            key: key
        });
    });

    chrome.storage.sync.set({
        selectedTemplate: selTemp,
        unselectedTemplate: unselTemp,
        useNewStyleLinks: NewStyleP,
        debug: debugP,
        overlay: overlayP,
        extraTemplates: extraTemplates
    }, function() {
        // Update status to let user know options were saved.
        var status = document.getElementById('status');
        status.textContent = 'Options saved.';
        setTimeout(function() {
            status.textContent = '';
        }, 750);
    });
}

// Restores select box and checkbox state using the preferences
// stored in chrome.storage.
function restore_options() {
    // Use default value color = 'red' and likesColor = true.
    chrome.storage.sync.get({
        selectedTemplate: 'l',
        unselectedTemplate: 'l',
        useNewStyleLinks: true,
        debug: false,
        overlay: true,
        extraTemplates: [
            {label: 'capture link', key: 'l'},
            {label: 'link to clocked', key: 'cl'},
            {label: 'clip to clocked', key: 'cp'}
        ]
    }, function(options) {
        document.getElementById('unselTemplate').value = options.unselectedTemplate;
        document.getElementById('selTemplate').value = options.selectedTemplate;
        document.getElementById('useNewStyle').checked = options.useNewStyleLinks;
        document.getElementById('debug').checked = options.debug;
        document.getElementById('overlay').checked = options.overlay;

        var tbody = document.querySelector('#extraTemplates tbody');
        while (tbody.firstChild)
            tbody.removeChild(tbody.firstChild);
        (options.extraTemplates || []).forEach(function(template) {
            addTemplateRow(template.label, template.key);
        });
    });
}
document.addEventListener('DOMContentLoaded', restore_options);
document.getElementById('save').addEventListener('click',
                                                 save_options);
document.getElementById('addTemplate').addEventListener('click',
                                                         function() { addTemplateRow(); });
