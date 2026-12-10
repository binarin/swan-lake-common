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


var defaultExtraTemplates = [
  {label: "capture link", key: "l"},
  {label: "link to clocked", key: "cl"},
  {label: "clip to clocked", key: "cp"}
];

chrome.runtime.onInstalled.addListener(function (details) {
  if (details.reason == "install")
    chrome.storage.sync.set(
      {
        selectedTemplate: 'l',
        unselectedTemplate: 'l',
        useNewStyleLinks: true,
        debug: false,
        overlay: true,
        extraTemplates: defaultExtraTemplates
      });
  else if ((details.reason == "update" && details.previousVersion.startsWith("0.1")))
    chrome.storage.sync.set(
      {
        selectedTemplate: 'l',
        unselectedTemplate: 'l',
        useNewStyleLinks: false,
        debug: false,
        overlay: true,
        extraTemplates: defaultExtraTemplates
      });
});

function captureInTab(tabId, template) {
  // Both scripts run in the same isolated world, so capture.js can read this.
  var setup = "window.orgCaptureTemplateOverride = " + JSON.stringify(template || null) + ";";
  chrome.tabs.executeScript(tabId, {code: setup}, function () {
    chrome.tabs.executeScript(tabId, {file: "capture.js"});
  });
}

chrome.browserAction.onClicked.addListener(function (tab) {
  captureInTab(tab.id, null);
});

chrome.commands.onCommand.addListener(function (command) {
  var match = /^capture-template-(\d+)$/.exec(command);
  if (!match)
    return;

  var index = parseInt(match[1], 10) - 1;
  chrome.storage.sync.get({extraTemplates: defaultExtraTemplates}, function (options) {
    var template = (options.extraTemplates || [])[index];
    if (!template || !template.key)
      return;
    chrome.tabs.query({active: true, currentWindow: true}, function (tabs) {
      if (tabs[0])
        captureInTab(tabs[0].id, template.key);
    });
  });
});
