// Debug smoke observer only; not part of the installed App source.
setInterval(() => {
  parent.postMessage({htmlAgentObservation:true,text:document.body.innerText,width:innerWidth,height:innerHeight,overflow:document.documentElement.scrollWidth>innerWidth+2}, '*');
}, 200);
addEventListener('message', event => {
  if(event.source===parent && event.data?.htmlAgentRefresh) document.getElementById('refresh')?.click();
});
