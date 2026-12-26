const total = shared(1);
const x = 2;
function gamma() { return shared(x) + total; }
