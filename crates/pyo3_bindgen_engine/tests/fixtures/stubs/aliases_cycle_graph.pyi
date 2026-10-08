type Alpha = Beta
type Beta = Gamma
type Gamma = Alpha
type Branch = Beta

def resolve(value: Branch) -> Alpha: ...
